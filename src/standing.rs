//! Standing leads (#1265): each repository's lead is declared in the fleet.toml of the machine
//! it runs on (`[leads."owner/repo"]`), not remembered by a coordinator session. The host
//! declares its set to the hub (`lead.declared`); the fold keeps one slot per lead with its
//! holder, its last starts and its phase (`state::LeadSlot`). Here the host reads the slot and
//! starts a lead of its own that is missing, ahead of the queue, within its spawn limits and
//! its quota. A lead that keeps going down is stopped (`lead.stopped`) and the root is told; a
//! person looks first. Everything that must survive a host restart is in the log.

use std::collections::BTreeMap;
use std::sync::Arc;

use chrono::{DateTime, Duration, Utc};

use crate::event::{
    COORDINATOR, DeclaredLead, Envelope, Known, LeadDeclared, LeadStopped, Level, MsgSent,
};
use crate::fleet_config::LeadDecl;
use crate::host::{Host, PublishOutcome};
use crate::state::{LeadPhase, LeadSlot, START_CAP, State};

/// How often the host reads its declarations and acts on them.
const EVERY: Duration = Duration::seconds(60);
/// A lead down this long is missing: a herdr restart offers its old session back first.
pub const DOWN_WAIT: Duration = Duration::minutes(2);
/// After an ok `spawn.result` the agent's `agent.up` may still be on its way.
pub const START_GRACE: Duration = Duration::minutes(3);
/// At most one start in this long.
pub const RETRY: Duration = Duration::minutes(10);
/// `START_CAP` starts in this long and it is missing again: stopped.
pub const CAP_WINDOW: Duration = Duration::minutes(60);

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
/// over, stopped, or down for less than `DOWN_WAIT`.
pub fn due(slot: &LeadSlot, now: DateTime<Utc>) -> Option<String> {
    match slot.phase() {
        LeadPhase::Missing { since, why } if now - *since >= DOWN_WAIT => Some(why.clone()),
        LeadPhase::Starting {
            answered: Some(at), ..
        } if now - *at >= START_GRACE => Some(format!(
            "its start was answered ok {} ago and it never came up",
            ago(now, *at)
        )),
        _ => None,
    }
}

/// One line on what the slot is now, for `doctor` and the handover.
pub fn describe(slot: &LeadSlot, now: DateTime<Utc>) -> String {
    match slot.phase() {
        LeadPhase::Up { .. } => format!("up as {}", slot.holder),
        LeadPhase::HandingOver { to, .. } => {
            format!("up as {}, handing over to {to}", slot.holder)
        }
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

/// What the host remembers between passes: when it last acted, and what it already told the
/// root in this run (load, quota, an unreadable brief, another host's claim). What must outlive
/// a restart (starts, stops) is in the log.
#[derive(Debug, Default)]
pub struct Seen {
    last: Option<DateTime<Utc>>,
    told: BTreeMap<String, String>,
}

/// One thing a pass does.
#[derive(Debug, Clone, PartialEq)]
pub enum Act {
    /// The hub's set for this host differs from the fleet.toml: declare it.
    Declare(Vec<DeclaredLead>),
    /// Start the missing lead.
    Start(Box<crate::event::SpawnRequested>),
    /// Stop starting it (`lead.stopped`).
    Stop { repo: String, why: String },
    /// Tell the root why a lead stays missing or stopped.
    Tell { repo: String, text: String },
}

/// What this host is, for a pass.
pub struct Me<'a> {
    pub host: &'a str,
    pub session: &'a str,
    /// Why this host may not start this declaration now (load, disk, memory, quota, an unknown
    /// profile); `None` when it may.
    pub blocked: &'a dyn Fn(&LeadDecl) -> Option<String>,
}

type Own<'a> = BTreeMap<String, (&'a String, &'a LeadDecl)>;

/// This host's declarations by repository in lower case, without those another host already
/// holds (the first claim stands), which come back as (repository, that host).
fn own<'a>(
    s: &State,
    decls: &'a BTreeMap<String, LeadDecl>,
    me: &Me,
) -> (Own<'a>, Vec<(String, String)>) {
    let mut mine = BTreeMap::new();
    let mut taken = Vec::new();
    for (repo, d) in decls
        .iter()
        .filter(|(_, d)| d.host.eq_ignore_ascii_case(me.host))
    {
        let key = repo.to_ascii_lowercase();
        match s.standing_leads.get(&key) {
            Some(slot) if slot.host != me.host => taken.push((repo.clone(), slot.host.clone())),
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

/// Pushes a tell unless this run already told the root the same about `repo`.
fn tell_once(acts: &mut Vec<Act>, told: &mut BTreeMap<String, String>, repo: &str, text: String) {
    if told.get(repo) != Some(&text) {
        told.insert(repo.to_string(), text.clone());
        acts.push(Act::Tell {
            repo: repo.to_string(),
            text,
        });
    }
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
    let (mine, taken) = own(s, decls, me);
    for (repo, other) in taken {
        let text = format!(
            "{} declares a standing lead of {repo}, and so does {other}, whose claim came first: {} starts none. Remove one of the two [leads] entries.",
            me.host, me.host
        );
        tell_once(&mut acts, &mut seen.told, &repo, text);
    }
    let declared: BTreeMap<String, DeclaredLead> = mine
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
            seen.told.remove(*repo);
        }
        let Some(why) = due(slot, now) else {
            continue;
        };
        if slot.starts.last().is_some_and(|l| now - l.at < RETRY) {
            continue;
        }
        let recent = slot
            .starts
            .iter()
            .filter(|l| now - l.at < CAP_WINDOW)
            .count();
        if recent >= START_CAP {
            let why = format!(
                "started {recent} times in the last {} min and it does not stay up; last: {why}",
                CAP_WINDOW.num_minutes()
            );
            acts.push(Act::Stop {
                repo: (*repo).clone(),
                why: why.clone(),
            });
            acts.push(Act::Tell {
                repo: (*repo).clone(),
                text: format!(
                    "standing lead {} of {repo} is STOPPED: {why}. {} starts it again once it comes up by hand or its [leads] entry changes; `agent-fleet doctor` shows it.",
                    slot.holder, me.host
                ),
            });
            continue;
        }
        let cannot = match (me.blocked)(d) {
            Some(b) => Some(b),
            None => match brief_of(&d.brief) {
                Err(e) => Some(format!("its brief {} cannot be read: {e}", d.brief)),
                Ok(b) if b.trim().is_empty() => Some(format!("its brief {} is empty", d.brief)),
                Ok(brief) => {
                    acts.push(Act::Start(Box::new(request(s, slot, d, me, brief, &why))));
                    None
                }
            },
        };
        if let Some(cannot) = cannot {
            let text = format!(
                "standing lead {} of {repo} is missing ({why}) and {} cannot start it: {cannot}. It tries again each minute; `agent-fleet doctor` shows it.",
                slot.holder, me.host
            );
            tell_once(&mut acts, &mut seen.told, repo, text);
        }
    }
    acts
}

/// The spawn of a missing lead: its holder, a domain lead under the root, in the host's own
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
    let name = slot
        .holder
        .rsplit('/')
        .next()
        .unwrap_or(&d.name)
        .to_string();
    crate::event::SpawnRequested {
        name: name.clone(),
        agent: slot.holder.clone(),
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
        expect: None,
        why: format!(
            "standing lead of {} is missing ({why}); declared in {}'s fleet.toml [leads]",
            slot.repo, me.host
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

/// The host's pass: read the machine's fleet.toml, then declare, start, stop and tell as
/// `plan` says. A missing fleet.toml declares no leads.
pub async fn serve(host: &Arc<Host>, s: &State, seen: &mut Seen) {
    let now = Utc::now();
    if seen.last.is_some_and(|t| now - t < EVERY) {
        return;
    }
    seen.last = Some(now);
    let Some(dir) = host.cfg.config_dir.as_deref() else {
        return;
    };
    let cfg = match std::fs::read_to_string(dir.join("fleet.toml")) {
        Ok(src) => match crate::fleet_config::FleetConfig::parse(&src) {
            Ok(c) => Some(c),
            Err(e) => {
                eprintln!("agent-fleet host: leads: fleet.toml: {e:#}");
                return;
            }
        },
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => {
            eprintln!("agent-fleet host: leads: read fleet.toml: {e}");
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
        let blocked = |d: &LeadDecl| -> Option<String> {
            if !pressure.is_empty() {
                return Some(format!(
                    "host {} is over its spawn limits: {}",
                    host.cfg.host,
                    pressure.join("; ")
                ));
            }
            let c = cfg.as_ref()?;
            let Some(p) = c.profiles.get(&d.profile) else {
                return Some(format!("its profile {} is not in fleet.toml", d.profile));
            };
            let kind = crate::spawn::quota_kind(p);
            crate::spawn::quota_gate(c, s, &host.cfg.host, &kind, now)
        };
        let me = Me {
            host: &host.cfg.host,
            session: &host.cfg.session,
            blocked: &blocked,
        };
        let brief_of = |p: &str| std::fs::read_to_string(expand(p)).map_err(|e| e.to_string());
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
            Act::Start(req) => {
                let (repo, why) = (req.repo.clone(), req.why.clone());
                let project = crate::spawn::task_project(&repo).to_string();
                let e = Envelope::new(host.actor(), project, Known::SpawnRequested(req));
                match host.publish_outcome(e).await {
                    PublishOutcome::Written => eprintln!("agent-fleet host: leads: {why}"),
                    // The hub's verdict: the same request cannot pass; the root hears it once.
                    PublishOutcome::Refused(r) => {
                        let text = format!(
                            "the hub refused the start of the standing lead of {repo}: {r}"
                        );
                        if seen.told.get(&repo) != Some(&text) {
                            seen.told.insert(repo.clone(), text.clone());
                            tell(host, &repo, text, seen).await;
                        }
                    }
                    PublishOutcome::Unwritten(r) => eprintln!(
                        "agent-fleet host: leads: start of {repo} not written: {r}; next pass"
                    ),
                }
            }
            Act::Stop { repo, why } => {
                let body = Known::LeadStopped(LeadStopped {
                    host: host.cfg.host.clone(),
                    repo,
                    why,
                });
                if !host.publish(host.presence(body)).await {
                    eprintln!("agent-fleet host: leads: the stop was not written; next pass");
                }
            }
            Act::Tell { repo, text } => tell(host, &repo, text, seen).await,
        }
    }
}

async fn tell(host: &Arc<Host>, repo: &str, text: String, seen: &mut Seen) {
    let m = Known::MsgSent(MsgSent {
        to: COORDINATOR.into(),
        kind: "BLOCKED".into(),
        reference: repo.to_string(),
        text,
        closes: Vec::new(),
        group: None,
    });
    if !host.publish(host.presence(m)).await {
        // Told again next pass.
        seen.told.remove(repo);
    }
}

/// `doctor`'s `lead` findings: each declared lead that is missing past `DOWN_WAIT`, whose start
/// never came up, or that is stopped.
pub fn findings(s: &State, now: DateTime<Utc>) -> Vec<(String, String)> {
    s.standing_leads
        .values()
        .filter(|l| matches!(l.phase(), LeadPhase::Stopped { .. }) || due(l, now).is_some())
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
