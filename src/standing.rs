//! Standing leads (#1265): each repository's lead is declared in the fleet.toml of the machine
//! it runs on (`[leads."owner/repo"]`), not remembered by a coordinator session. The host
//! declares its set to the hub (`lead.declared`); the fold keeps one slot per lead with its
//! holder, its last starts and its phase (`state::LeadSlot`). Here the host reads the slot and
//! starts a lead of its own that is missing, ahead of the queue, within its spawn limits and
//! its quota. A lead that keeps going down is stopped (`lead.stopped`) and the root is told; a
//! person looks first. Everything that must survive a host restart is in the log.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::Arc;

use anyhow::Context as _;

use chrono::{DateTime, Duration, Utc};

use crate::event::{
    COORDINATOR, DeclaredLead, Envelope, Known, LeadDeclared, LeadStopped, Level, MsgSent,
};
use crate::fleet_config::{FleetConfig, LeadDecl};
use crate::host::{Host, PublishOutcome};
use crate::state::{DAY_CAP, LeadPhase, LeadSlot, START_CAP, START_GRACE, State};

/// How often the host reads its declarations and acts on them.
const EVERY: Duration = Duration::seconds(60);
/// A lead down this long is missing: a herdr restart offers its old session back first.
pub const DOWN_WAIT: Duration = Duration::minutes(2);
/// At most one start in this long.
pub const RETRY: Duration = Duration::minutes(10);
/// `START_CAP` starts in this long and it is missing again: stopped.
pub const CAP_WINDOW: Duration = Duration::minutes(60);
/// `DAY_CAP` starts in this long: a lead that dies slowly is stopped too.
pub const DAY: Duration = Duration::hours(24);
/// An entry gone from the fleet.toml is withdrawn after this long: an editor that replaces the
/// file leaves it missing or empty for a moment.
pub const GONE_WAIT: Duration = Duration::minutes(5);
/// A retire with no result after this long is a finding: its host answers within 15 min.
const RETIRE_WAIT: Duration = Duration::minutes(20);

/// The agent id a declaration names on `host`.
pub fn agent_id(host: &str, session: &str, name: &str) -> String {
    format!("agent:{host}/{session}/{name}")
}

fn ago(now: DateTime<Utc>, t: DateTime<Utc>) -> String {
    let m = (now - t).num_minutes().max(0);
    if m < 60 {
        format!("{m}m")
    } else {
        format!("{}h{:02}m", m / 60, m % 60)
    }
}

/// Why the host should start the slot's lead now, or `None`: it is up, starting, handing
/// over, being retired, stopped, or down for less than `DOWN_WAIT`.
pub fn due(slot: &LeadSlot, now: DateTime<Utc>) -> Option<String> {
    match slot.phase() {
        LeadPhase::Missing { since, why } if now - *since >= DOWN_WAIT => Some(why.clone()),
        LeadPhase::Starting {
            answered: Some(at), ..
        } if now - *at >= START_GRACE => Some(format!(
            "its start was answered ok {} ago and it never came up",
            ago(now, *at)
        )),
        LeadPhase::HandingOver {
            to,
            answered: Some(at),
            holder_down: Some(down),
            stopped: None,
            ..
        } if now - *at.max(down) >= START_GRACE => Some(format!(
            "it is down and its replacement {to}, answered ok {} ago, never came up",
            ago(now, *at)
        )),
        _ => None,
    }
}

/// One line on what the slot is now, for `doctor` and the handover.
pub fn describe(slot: &LeadSlot, now: DateTime<Utc>) -> String {
    match slot.phase() {
        LeadPhase::Up { .. } => format!("up as {}", slot.holder),
        LeadPhase::HandingOver { to, answered, .. } => match (due(slot, now), answered) {
            (Some(why), _) => format!("MISSING: {why}"),
            (None, Some(at)) if now - *at >= START_GRACE => format!(
                "handing over from {} to {to}, which was answered ok {} ago and never came up",
                slot.holder,
                ago(now, *at)
            ),
            _ => format!("handing over from {} to {to}", slot.holder),
        },
        LeadPhase::Retiring { since, .. } => format!(
            "being retired since {} ago, not started until the retire is answered",
            ago(now, *since)
        ),
        LeadPhase::Starting { .. } => match due(slot, now) {
            Some(why) => format!("MISSING: {why}"),
            None => "starting".into(),
        },
        LeadPhase::Missing { since, why } => format!("MISSING for {}: {why}", ago(now, *since)),
        LeadPhase::Stopped { why, at } => format!(
            "STOPPED {} ago, not started again until it comes up by hand or its [leads] entry changes: {why}",
            ago(now, *at)
        ),
    }
}

/// Why the root is told about a lead. The root hears each cause once while the lead stays
/// missing, however the figures in its text move.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Cause {
    /// Another host declared the repository first.
    Claim,
    /// The host is over its spawn limits.
    Limits,
    Quota,
    /// The profile is not in fleet.toml.
    Profile,
    /// The brief is unreadable or empty.
    Brief,
    /// Another agent may lead the repository already.
    OtherLead,
    /// The hub refused the start.
    Refused,
}

/// What the host remembers between passes: when it last acted, which causes it already told
/// the root in this run, and since when an entry is gone from the file. What must outlive a
/// restart (starts, stops) is in the log.
#[derive(Debug, Default)]
pub struct Seen {
    last: Option<DateTime<Utc>>,
    /// (repository, cause).
    told: BTreeSet<(String, Cause)>,
    gone: BTreeMap<String, DateTime<Utc>>,
}

/// One thing a pass does.
#[derive(Debug, Clone, PartialEq)]
pub enum Act {
    /// The hub's set for this host differs from the fleet.toml: declare it.
    Declare(Vec<DeclaredLead>),
    /// Start the missing lead.
    Start(Box<crate::event::SpawnRequested>),
    /// Stop starting it (`lead.stopped`) and, once that is written, tell the root `text`.
    Stop {
        repo: String,
        why: String,
        text: String,
    },
    /// Tell the root why a lead stays missing.
    Tell {
        repo: String,
        cause: Cause,
        text: String,
    },
}

/// What this host is, for a pass.
pub struct Me<'a> {
    pub host: &'a str,
    pub session: &'a str,
    /// Why this host may not start this declaration now (load, disk, memory, quota, an unknown
    /// profile); `None` when it may.
    pub blocked: &'a dyn Fn(&LeadDecl) -> Option<(Cause, String)>,
}

type Own<'a> = BTreeMap<String, (&'a String, &'a LeadDecl)>;

/// This host's declarations by repository in lower case, without those another host already
/// holds (the first claim stands until it lapses), which come back as (repository, that host).
fn own<'a>(
    s: &State,
    decls: &'a BTreeMap<String, LeadDecl>,
    me: &Me,
    now: DateTime<Utc>,
) -> (Own<'a>, Vec<(String, String)>) {
    let mut mine = BTreeMap::new();
    let mut taken = Vec::new();
    for (repo, d) in decls
        .iter()
        .filter(|(_, d)| d.host.eq_ignore_ascii_case(me.host))
    {
        let key = repo.to_ascii_lowercase();
        match s.standing_leads.get(&key) {
            Some(slot) if slot.host != me.host && !s.claim_lapsed(slot, now) => {
                taken.push((repo.clone(), slot.host.clone()))
            }
            _ => {
                mine.insert(key, (repo, d));
            }
        }
    }
    (mine, taken)
}

/// What a slot is declared as, to compare the hub's set with the file's.
fn declared_of(l: &LeadSlot) -> DeclaredLead {
    DeclaredLead {
        repo: l.repo.clone(),
        agent: l.agent.clone(),
        profile: l.profile.clone(),
        brief: l.brief.clone(),
    }
}

/// Pushes a tell unless this run already told the root this cause about `repo`.
fn tell_once(acts: &mut Vec<Act>, seen: &mut Seen, repo: &str, cause: Cause, text: String) {
    if seen.told.insert((repo.to_string(), cause)) {
        acts.push(Act::Tell {
            repo: repo.to_string(),
            cause,
            text,
        });
    }
}

/// Why a lead with these starts is not started again: a cap is reached.
fn capped(slot: &LeadSlot, now: DateTime<Utc>) -> Option<String> {
    let within = |w: Duration| slot.starts.iter().filter(|l| now - l.at < w).count();
    if within(CAP_WINDOW) >= START_CAP {
        return Some(format!(
            "started {START_CAP} times in the last {} min",
            CAP_WINDOW.num_minutes()
        ));
    }
    (within(DAY) >= DAY_CAP)
        .then(|| format!("started {DAY_CAP} times in the last {} h", DAY.num_hours()))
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
    let (mine, taken) = own(s, decls, me, now);
    // A claim conflict that ended is told again if it comes back.
    seen.told
        .retain(|(repo, c)| *c != Cause::Claim || taken.iter().any(|(r, _)| r == repo));
    for (repo, other) in taken {
        let text = format!(
            "{} declares a standing lead of {repo}, and so does {other}, whose claim came first: {} starts none. Remove one of the two [leads] entries.",
            me.host, me.host
        );
        tell_once(&mut acts, seen, &repo, Cause::Claim, text);
    }
    let mut declared: BTreeMap<String, DeclaredLead> = mine
        .iter()
        .map(|(key, (repo, d))| {
            let l = DeclaredLead {
                repo: (*repo).clone(),
                agent: agent_id(me.host, me.session, &d.name),
                profile: d.profile.clone(),
                brief: d.brief.clone(),
            };
            (key.clone(), l)
        })
        .collect();
    let hub: BTreeMap<String, DeclaredLead> = s
        .standing_leads
        .iter()
        .filter(|(_, l)| l.host == me.host)
        .map(|(key, l)| (key.clone(), declared_of(l)))
        .collect();
    // An entry that is gone stays declared until it has been gone for `GONE_WAIT`; one the
    // file moved to another host goes at once.
    seen.gone
        .retain(|key, _| hub.contains_key(key) && !declared.contains_key(key));
    for (key, l) in &hub {
        if declared.contains_key(key) || decls.keys().any(|r| r.eq_ignore_ascii_case(key)) {
            continue;
        }
        let since = *seen.gone.entry(key.clone()).or_insert(now);
        if now - since < GONE_WAIT {
            declared.insert(key.clone(), l.clone());
        }
    }
    if declared != hub {
        acts.push(Act::Declare(declared.into_values().collect()));
        // The slots are acted on once the hub has folded this set.
        return acts;
    }
    for (key, (repo, d)) in &mine {
        let Some(slot) = s.standing_leads.get(key) else {
            continue;
        };
        if matches!(slot.phase(), LeadPhase::Up { .. }) {
            seen.told.retain(|(r, _)| r != *repo);
        }
        let Some(why) = due(slot, now) else {
            continue;
        };
        if slot.starts.last().is_some_and(|l| now - l.at < RETRY) {
            continue;
        }
        // The caps are of the agent that kept dying, not of the one a changed entry names.
        if !slot.name_due
            && let Some(cap) = capped(slot, now)
        {
            let why = format!("{cap} and it does not stay up; last: {why}");
            let text = format!(
                "standing lead {} of {repo} is STOPPED: {why}. {} starts it again once it comes up by hand or its [leads] entry changes; `agent-fleet doctor` shows it.",
                slot.holder, me.host
            );
            acts.push(Act::Stop {
                repo: (*repo).clone(),
                why,
                text,
            });
            continue;
        }
        let ready = || -> Result<String, (Cause, String)> {
            // Whatever the phase says: never a second lead beside one that is up.
            if let Some(other) = s.other_lead(slot, now) {
                return Err((
                    Cause::OtherLead,
                    format!(
                        "{other} is up as a domain lead and leads it already, or may. Name it in [leads], or retire it"
                    ),
                ));
            }
            if let Some(b) = (me.blocked)(d) {
                return Err(b);
            }
            match brief_of(&d.brief) {
                Err(e) => Err(format!("its brief {} cannot be read: {e}", d.brief)),
                Ok(b) if b.trim().is_empty() => Err(format!("its brief {} is empty", d.brief)),
                Ok(b) => Ok(b),
            }
            .map_err(|e| (Cause::Brief, e))
        };
        match ready() {
            Ok(brief) => acts.push(Act::Start(Box::new(request(s, slot, d, me, brief, &why)))),
            Err((cause, cannot)) => {
                let text = format!(
                    "standing lead {} of {repo} is missing ({why}) and {} cannot start it: {cannot}. It tries again each minute; `agent-fleet doctor` shows it.",
                    slot.next_agent(),
                    me.host
                );
                tell_once(&mut acts, seen, repo, cause, text);
            }
        }
    }
    acts
}

/// The spawn of a missing lead: its holder, or the agent a changed entry names, a domain lead under the root, in the host's own
/// checkout, as `spawn --level domain-lead` would run it.
fn request(
    s: &State,
    slot: &LeadSlot,
    d: &LeadDecl,
    me: &Me,
    brief: String,
    why: &str,
) -> crate::event::SpawnRequested {
    let root = s.root_coordinator_holder().unwrap_or(COORDINATOR);
    let agent = slot.next_agent();
    let name = crate::agent_id::short(agent).to_string();
    crate::event::SpawnRequested {
        class: None,
        estimate: None,
        role: None,
        name: name.clone(),
        agent: agent.to_string(),
        host: me.host.to_string(),
        session: me.session.to_string(),
        repo: slot.repo.clone(),
        issue: None,
        branch: name,
        profile: d.profile.clone(),
        brief,
        level: Some(Level::DomainLead),
        lead: Some(root.to_string()),
        worktree: None,
        in_place: true,
        replaces: None,
        handoff: None,
        takes_name: None,
        expect: None,
        mcp: Vec::new(),
        needs: None,
        why: format!(
            "standing lead of {} is missing ({why}); declared in {}'s fleet.toml [leads]",
            slot.repo, me.host
        ),
    }
}

/// The machine's fleet.toml in `dir`, when it declares a lead: else `None`, whatever else the
/// file leaves out (one that only sets `mux` is no project config, #1456). `Err`: the file
/// cannot be read, or declares leads and does not parse.
fn leads_config(dir: &Path) -> anyhow::Result<Option<FleetConfig>> {
    if crate::fleet_config::leads(dir)?.is_empty() {
        return Ok(None);
    }
    let src = std::fs::read_to_string(dir.join("fleet.toml")).context("read fleet.toml")?;
    FleetConfig::parse(&src).map(Some)
}

/// The host's pass: read the machine's fleet.toml, then declare, start, stop and tell as
/// `plan` says. A missing fleet.toml names no leads.
pub async fn serve(host: &Arc<Host>, s: &State, seen: &mut Seen) {
    let now = Utc::now();
    if seen.last.is_some_and(|t| now - t < EVERY) {
        return;
    }
    seen.last = Some(now);
    let Some(dir) = host.cfg.config_dir.as_deref() else {
        return;
    };
    let cfg = match leads_config(dir) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("agent-fleet host: leads: {e:#}");
            return;
        }
    };
    let empty = BTreeMap::new();
    let decls = cfg.as_ref().map_or(&empty, |c| &c.leads);
    let pressure = cfg
        .as_ref()
        .map(|c| crate::spawn::host_pressure(c, s, &host.cfg.host))
        .unwrap_or_default();
    // The plan is made in a block: its closures are not `Send` and must not live across an await.
    let acts = {
        let blocked = |d: &LeadDecl| -> Option<(Cause, String)> {
            if !pressure.is_empty() {
                let text = format!(
                    "host {} is over its spawn limits: {}",
                    host.cfg.host,
                    pressure.join("; ")
                );
                return Some((Cause::Limits, text));
            }
            let c = cfg.as_ref()?;
            let Some(p) = c.profiles.get(&d.profile) else {
                let text = format!("its profile {} is not in fleet.toml", d.profile);
                return Some((Cause::Profile, text));
            };
            let kind = crate::fleet_config::quota_kind(p);
            crate::spawn::quota_gate(c, s, &host.cfg.host, &kind, now).map(|q| (Cause::Quota, q))
        };
        let me = Me {
            host: &host.cfg.host,
            session: &host.cfg.session,
            blocked: &blocked,
        };
        let brief_of =
            |p: &str| std::fs::read_to_string(crate::tmpdir::expand(p)).map_err(|e| e.to_string());
        plan(s, decls, &me, &brief_of, seen, now)
    };
    for act in acts {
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
            Act::Start(mut req) => {
                let checkout = host.cfg.checkouts_now().ok();
                let checkout = checkout.as_ref().and_then(|c| c.get(&req.repo));
                briefed(&mut req, dir, checkout.map(std::path::PathBuf::as_path));
                let (repo, why) = (req.repo.clone(), req.why.clone());
                let project = crate::state::task_project(&repo).to_string();
                let e = Envelope::new(host.actor(), project, Known::SpawnRequested(req));
                match host.publish_outcome(e).await {
                    PublishOutcome::Written { .. } => eprintln!("agent-fleet host: leads: {why}"),
                    // The hub's verdict: the same request cannot pass; the root hears it once.
                    PublishOutcome::Refused(r) => {
                        let text = format!(
                            "the hub refused the start of the standing lead of {repo}: {r}"
                        );
                        let key = (repo.clone(), Cause::Refused);
                        if seen.told.insert(key.clone()) && !tell(host, &repo, text).await {
                            seen.told.remove(&key);
                        }
                    }
                    PublishOutcome::Unwritten(r) => eprintln!(
                        "agent-fleet host: leads: start of {repo} not written: {r}; next pass"
                    ),
                }
            }
            Act::Stop { repo, why, text } => {
                let body = Known::LeadStopped(LeadStopped {
                    host: host.cfg.host.clone(),
                    repo: repo.clone(),
                    why,
                });
                if !host.publish(host.presence(body)).await {
                    eprintln!("agent-fleet host: leads: the stop was not written; next pass");
                } else if !tell(host, &repo, text).await {
                    eprintln!(
                        "agent-fleet host: leads: the stop of {repo} was not told; doctor shows it"
                    );
                }
            }
            Act::Tell { repo, cause, text } => {
                if !tell(host, &repo, text).await {
                    // Told again next pass.
                    seen.told.remove(&(repo, cause));
                }
            }
        }
    }
}

/// The text of a standing lead's start: its brief as declared, then the project lead's layers.
fn briefed(req: &mut crate::event::SpawnRequested, dir: &Path, checkout: Option<&Path>) {
    let level = crate::event::Level::DomainLead;
    match crate::roles::with_role(req.brief.clone(), level, true, Some(dir), checkout) {
        Ok(brief) => req.brief = brief,
        Err(e) => eprintln!("agent-fleet host: leads: the role's text: {e:#}"),
    }
}

/// Tells the root `BLOCKED`; whether it was written.
async fn tell(host: &Arc<Host>, repo: &str, text: String) -> bool {
    let m = Known::MsgSent(MsgSent {
        to: COORDINATOR.into(),
        kind: "BLOCKED".into(),
        reference: repo.to_string(),
        text,
        closes: Vec::new(),
        group: None,
        answer_by: None,
    });
    host.publish(host.presence(m)).await
}

/// `doctor`'s `lead` findings: each declared lead that is missing past `DOWN_WAIT`, whose start
/// or handoff never came up, whose retire got no answer, or that is stopped.
pub fn findings(s: &State, now: DateTime<Utc>) -> Vec<(String, String)> {
    s.standing_leads
        .values()
        .filter(|l| {
            due(l, now).is_some()
                || match l.phase() {
                    LeadPhase::Stopped { .. } => true,
                    LeadPhase::HandingOver {
                        answered: Some(at), ..
                    } => now - *at >= START_GRACE,
                    LeadPhase::Retiring { since, .. } => now - *since >= RETIRE_WAIT,
                    _ => false,
                }
        })
        .map(|l| {
            (
                l.holder.clone(),
                format!(
                    "standing lead of {} is {}; host {} (fleet.toml [leads])",
                    l.repo,
                    describe(l, now),
                    l.host
                ),
            )
        })
        .collect()
}

#[cfg(test)]
mod tests;
