//! The host's pass that says `lead_advice::advice` (#2009): a tell to the coordinator and to the
//! overloaded lead for each new verdict on it: a verdict is said once in a case, which ends when
//! the lead has been inside its limits for `SAME_CASE`. Only the host of the root coordinator
//! says it. What was said stands in `lead_advice.json` in the data dir.
//!
//! The same pass rings the coordinator about work for a free lead (`lead_advice::offers`, #2576),
//! once per free stretch of a lead: `lead_offers.json` holds what it was told. While no host has
//! room nothing is said, and the stretch is not used up.
//!
//! And it rings the coordinator about a lead that is gone and still named (`gone_leads`, #2823):
//! at once, again after `WAITING_MIN`, then once a day. `lead_gone.json` holds what it rang.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::Arc;
use std::time::Instant;

use chrono::{DateTime, Duration, Utc};
use serde::{Deserialize, Serialize};

use crate::event::{Known, MsgSent};
use crate::fleet_config::LeadLimits;
use crate::host::Host;
use crate::host::gate_green::Found;
use crate::lead_advice::{Advice, Lost, Offer, Offers, Verdict, gone_leads, left_by};
use crate::state::{State, WAITING_MIN};

/// The kind of the tell.
const ADVICE: &str = "ADVICE";
const PASS_EVERY: std::time::Duration = std::time::Duration::from_secs(60);
/// A lead over again within this long is the same case: nothing new is said.
const SAME_CASE: Duration = Duration::hours(6);

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct Said {
    /// Every verdict said in this case. Room moves every few minutes, and the verdict with it.
    #[serde(default)]
    verdicts: Vec<Verdict>,
    /// When the lead was last over its limits.
    over: DateTime<Utc>,
}

/// By lead id.
type Ledger = BTreeMap<String, Said>;

#[derive(Default)]
pub struct Seen {
    at: Option<Instant>,
}

/// The advices to say now, and the ledger after saying them.
fn plan(due: Vec<Advice>, mut ledger: Ledger, now: DateTime<Utc>) -> (Vec<Advice>, Ledger) {
    ledger.retain(|_, s| now - s.over < SAME_CASE);
    let mut say = Vec::new();
    for a in due {
        let said = ledger.entry(a.lead.clone()).or_insert(Said {
            verdicts: Vec::new(),
            over: now,
        });
        said.over = now;
        if !said.verdicts.contains(&a.verdict) {
            said.verdicts.push(a.verdict.clone());
            say.push(a);
        }
    }
    (say, ledger)
}

/// The ledger in `file`, and whether it has to be written whatever it holds: one that does not
/// parse is said once and started anew, at the price of one repeated tell. One that cannot be
/// read is an error.
fn read<T: Default + serde::de::DeserializeOwned>(file: &Path) -> std::io::Result<(T, bool)> {
    let text = match std::fs::read_to_string(file) {
        Ok(text) => text,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(Default::default()),
        Err(err) => return Err(err),
    };
    Ok(match serde_json::from_str(&text) {
        Ok(ledger) => (ledger, false),
        Err(err) => {
            eprintln!("agent-fleet host: {}: {err}; started anew", file.display());
            (T::default(), true)
        }
    })
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct Told {
    task: String,
    at: DateTime<Utc>,
}

/// By lead id: what the coordinator was rung about in the lead's free stretch.
type Rung = BTreeMap<String, Told>;

/// `rung` without the stretches that are over: something waited on the lead since, or the lead
/// is not remembered at all.
fn still_free(mut rung: Rung, s: &State, now: DateTime<Utc>) -> Rung {
    rung.retain(|lead, told| {
        s.agents.may_be_remembered(lead, now)
            && !s
                .lead_load
                .waits
                .iter()
                .any(|w| w.lead == *lead && w.since > told.at)
    });
    rung
}

/// The offers to ring about now, and what stands as told after it.
fn ring(
    s: &State,
    limits: &dyn Fn(Option<&str>) -> LeadLimits,
    rung: Rung,
    room: bool,
    gates: &Found,
    now: DateTime<Utc>,
) -> (Vec<Offer>, Rung) {
    let mut rung = still_free(rung, s, now);
    // Work nobody can start: nothing is said and nothing new counts as said.
    if !room {
        return (Vec::new(), rung);
    }
    let told: BTreeSet<String> = rung.keys().cloned().collect();
    let mut taken: BTreeSet<String> = rung.values().map(|t| t.task.clone()).collect();
    // Ended a moment ago by the pass before this one, and `s` does not say so yet.
    taken.extend(gates.ended.iter().cloned());
    let mut say = crate::lead_advice::offers(s, limits, &told, &taken, now).offers;
    for o in &mut say {
        o.gate_green = gates.green.get(&o.task).cloned();
        let task = o.task.clone();
        rung.insert(o.lead.clone(), Told { task, at: now });
    }
    (say, rung)
}

/// Whether any host has room for another agent, by what `room` reads.
pub(crate) fn has_room(s: &State, now: DateTime<Utc>) -> bool {
    let rooms = crate::room::room(s, &Default::default(), now);
    rooms.is_empty() || rooms.iter().any(|r| r.heavy + r.light > 0)
}

/// This machine's `[lead_limits]` by repository; a config that does not read is said and the
/// defaults stand.
fn limits(config_dir: Option<&Path>) -> impl Fn(Option<&str>) -> LeadLimits {
    let limits = match config_dir.map(crate::fleet_config::lead_limits) {
        Some(Ok(l)) => l,
        Some(Err(err)) => {
            eprintln!("agent-fleet: {err:#}");
            Default::default()
        }
        None => Default::default(),
    };
    move |r: Option<&str>| {
        r.and_then(|r| limits.iter().find(|(k, _)| k.eq_ignore_ascii_case(r)))
            .map_or_else(LeadLimits::default, |(_, l)| *l)
    }
}

/// What is advised now.
pub(crate) fn advised(s: &State, config_dir: Option<&Path>) -> Vec<Advice> {
    let now = Utc::now();
    crate::lead_advice::advice(s, &limits(config_dir), has_room(s, now), now)
}

/// What `doctor` shows of work for free leads.
pub(crate) fn offered(s: &State, config_dir: Option<&Path>) -> Offers {
    let (none, now) = (BTreeSet::new(), Utc::now());
    let mut found = crate::lead_advice::offers(s, &limits(config_dir), &none, &none, now);
    found.no_room = !has_room(s, now);
    found
}

/// Replaces `file` with `value`, whole or not at all.
fn save(file: &Path, value: &impl Serialize) -> std::io::Result<()> {
    let tmp = file.with_extension("json.tmp");
    let bytes = serde_json::to_vec_pretty(value).map_err(std::io::Error::other)?;
    std::fs::write(&tmp, bytes)?;
    std::fs::rename(&tmp, file)
}

pub(crate) async fn serve(host: &Arc<Host>, s: &State, seen: &mut Seen, gates: &Found) {
    if seen.at.is_some_and(|at| at.elapsed() < PASS_EVERY) {
        return;
    }
    seen.at = Some(Instant::now());
    let Some(root) = s
        .coordinator()
        .filter(|r| s.agents.get(r).is_some_and(|a| a.host == host.cfg.host))
    else {
        return;
    };
    advise(host, s, root).await;
    offer(host, s, root, gates).await;
    mend(host, s, root).await;
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct Rang {
    lead: String,
    first: DateTime<Utc>,
    last: DateTime<Utc>,
    times: u32,
}

/// By what was lost (`Lost::what`).
type Missing = BTreeMap<String, Rang>;

/// The one tell that is due, over every gone lead, and what stands as rung after it.
fn missing(
    gone: BTreeMap<String, Vec<Lost>>,
    mut rung: Missing,
    now: DateTime<Utc>,
) -> (Option<String>, Missing) {
    // Back, or replaced: forgotten, so that going again is new.
    rung.retain(|what, r| {
        (gone.get(&r.lead)).is_some_and(|lost| lost.iter().any(|l| l.what() == *what))
    });
    let term = Duration::minutes(WAITING_MIN as i64);
    let mut says = Vec::new();
    for (lead, lost) in gone {
        let mut due = Vec::new();
        for l in lost {
            let what = l.what();
            let r = rung.get(&what).filter(|r| r.lead == lead);
            let is_due = r.is_none_or(|r| match r.times {
                1 => now - r.first >= term,
                _ => now - r.last >= Duration::days(1),
            });
            if !is_due {
                continue;
            }
            let (first, times) = r.map_or((now, 0), |r| (r.first, r.times));
            let rang = Rang {
                lead: lead.clone(),
                first,
                last: now,
                times: times + 1,
            };
            rung.insert(what, rang);
            due.push(l);
        }
        if !due.is_empty() {
            says.push(left_by(&lead, &due));
        }
    }
    let text = (!says.is_empty()).then(|| {
        format!(
            "name or start another lead now, do not ask the person. {}",
            says.join(". ")
        )
    });
    (text, rung)
}

async fn mend(host: &Arc<Host>, s: &State, root: &str) {
    let file = host.cfg.data_dir.join("lead_gone.json");
    let (before, anew) = match read::<Missing>(&file) {
        Ok(read) => read,
        Err(err) => return eprintln!("agent-fleet host: {}: {err}", file.display()),
    };
    let now = Utc::now();
    let mut gone = gone_leads(s, now);
    // What a crash took here and the return has not given up on is no lead to replace.
    let coming = crate::host::still_coming(&host.cfg.data_dir);
    gone.retain(|lead, _| !coming.contains(lead));
    let (say, after) = missing(gone, before.clone(), now);
    if (anew || after != before)
        && let Err(err) = save(&file, &after)
    {
        return eprintln!("agent-fleet host: {}: {err}", file.display());
    }
    if let Some(text) = say {
        tell(host, root.to_string(), "leads:gone".into(), text).await;
    }
}

async fn advise(host: &Arc<Host>, s: &State, root: &str) {
    let file = host.cfg.data_dir.join("lead_advice.json");
    let (before, anew) = match read::<Ledger>(&file) {
        Ok(read) => read,
        Err(err) => return eprintln!("agent-fleet host: {}: {err}", file.display()),
    };
    let due = advised(s, host.cfg.config_dir.as_deref());
    let now = Utc::now();
    let (say, after) = plan(due, before.clone(), now);
    // Saved first: a pass that cannot remember what it said says nothing.
    if (anew || after != before)
        && let Err(err) = save(&file, &after)
    {
        return eprintln!("agent-fleet host: {}: {err}", file.display());
    }
    for a in say {
        let mut to = vec![root.to_string()];
        if a.lead != root {
            to.push(a.lead.clone());
        }
        let reference = format!("leads:{}", crate::agent_id::short(&a.lead));
        for to in to {
            tell(host, to, reference.clone(), a.text()).await;
        }
    }
}

async fn offer(host: &Arc<Host>, s: &State, root: &str, gates: &Found) {
    let file = host.cfg.data_dir.join("lead_offers.json");
    let (before, anew) = match read::<Rung>(&file) {
        Ok(read) => read,
        Err(err) => return eprintln!("agent-fleet host: {}: {err}", file.display()),
    };
    let limits = limits(host.cfg.config_dir.as_deref());
    let now = Utc::now();
    let (say, after) = ring(s, &limits, before.clone(), has_room(s, now), gates, now);
    if (anew || after != before)
        && let Err(err) = save(&file, &after)
    {
        return eprintln!("agent-fleet host: {}: {err}", file.display());
    }
    for o in say {
        let reference = format!("free:{}", crate::agent_id::short(&o.lead));
        tell(host, root.to_string(), reference, o.text()).await;
    }
}

async fn tell(host: &Arc<Host>, to: String, reference: String, text: String) {
    host.publish(host.presence(Known::MsgSent(MsgSent {
        to,
        kind: ADVICE.into(),
        reference,
        text,
        closes: Vec::new(),
        group: None,
        answer_by: None,
    })))
    .await;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_advice_is_said_when_it_changes_and_not_while_it_stands() {
        let at = |h: i64| DateTime::<Utc>::UNIX_EPOCH + Duration::hours(h);
        let advice = |v: Verdict| Advice {
            lead: "agent:h/s/lead".into(),
            verdict: v,
            headline: "lead is over".into(),
            lines: vec![],
        };
        let step = |v: Option<Verdict>, ledger: Ledger, h: i64| {
            let (say, ledger) = plan(v.map(advice).into_iter().collect(), ledger, at(h));
            (say.len(), ledger)
        };
        let (said, l) = step(Some(Verdict::SecondLead), Ledger::new(), 0);
        assert_eq!(said, 1);
        let (said, l) = step(Some(Verdict::SecondLead), l, 5);
        assert_eq!(said, 0, "it stands");
        let (said, l) = step(None, l, 8);
        assert_eq!(said, 0);
        let (said, l) = step(Some(Verdict::SecondLead), l, 10);
        assert_eq!(said, 0, "back within the same case");
        let (said, l) = step(Some(Verdict::NoRoom), l, 11);
        assert_eq!(said, 1, "it changed");
        let (said, l) = step(Some(Verdict::SecondLead), l, 11);
        assert_eq!(said, 0, "said in this case already");
        let (said, l) = step(Some(Verdict::NoRoom), l, 12);
        assert_eq!(said, 0, "so was this one");
        let (said, _) = step(Some(Verdict::NoRoom), l, 19);
        assert_eq!(said, 1, "a new case");
    }

    #[test]
    fn work_is_rung_once_until_something_waited_on_the_lead_again() {
        let at =
            |m: i64| DateTime::<Utc>::UNIX_EPOCH + Duration::days(20_000) + Duration::minutes(m);
        let mut s = State::default();
        let lead = "agent:h/s/lead";
        let mut told = Rung::new();
        told.insert(
            lead.into(),
            Told {
                task: "task:r/1".into(),
                at: at(0),
            },
        );
        assert!(
            still_free(told.clone(), &s, at(1)).is_empty(),
            "a lead nothing remembers is no stretch"
        );
        let up = serde_json::json!({"id": crate::event::new_id(), "v": 1, "ts": at(0),
            "actor": {"kind": "host", "id": "host:h"}, "project": "p", "type": "agent.up",
            "data": {"agent": lead, "host": "h", "state": "idle"}});
        s.apply(&serde_json::from_value(up).unwrap());
        assert_eq!(still_free(told.clone(), &s, at(1)), told, "it stands");
        let wait = serde_json::json!({"lead": lead, "who": "a", "kind": "READY", "since": at(2)});
        s.lead_load
            .waits
            .push(serde_json::from_value(wait).unwrap());
        assert!(still_free(told, &s, at(3)).is_empty(), "a new stretch");
    }

    #[test]
    fn with_no_room_nothing_is_said_and_the_offer_is_kept() {
        let start = DateTime::<Utc>::UNIX_EPOCH + Duration::days(20_000);
        let lead = "agent:h/s/lead";
        let mut s = State::default();
        let mut put = |by: &str, kind: &str, task: Option<&str>, data: serde_json::Value| {
            let actor = by.split(':').next().unwrap();
            let mut e = serde_json::json!({"id": crate::event::new_id(), "v": 1, "ts": start,
                "actor": {"kind": actor, "id": by}, "project": "r", "type": kind, "data": data});
            if let Some(task) = task {
                e["task"] = serde_json::json!(task);
            }
            s.apply(&serde_json::from_value(e).unwrap());
        };
        let up = serde_json::json!({"agent": lead, "host": "h", "state": "idle"});
        put("host:h", "agent.up", None, up);
        let role = serde_json::json!({"agent": lead, "level": "domain-lead"});
        put("host:h", "agent.role", None, role);
        let spawn = serde_json::json!({"name": "a", "agent": "agent:h/s/a", "host": "h",
            "session": "s", "repo": "o/r", "branch": "a", "profile": "claude", "brief": "b",
            "lead": lead, "why": "w"});
        put(lead, "spawn.requested", None, spawn);
        let report = serde_json::json!({"agent": "agent:h/s/a", "host": "h", "state": "idle"});
        put("host:h", "agent.up", None, report);
        let role =
            serde_json::json!({"agent": "agent:h/s/a", "level": "implementer", "lead": lead});
        put("host:h", "agent.role", None, role);
        let title = serde_json::json!({"title": "t"});
        put(lead, "task.created", Some("task:r/1"), title);

        let limits = |_: Option<&str>| LeadLimits::default();
        let now = start + Duration::hours(1);
        let (say, rung) = ring(&s, &limits, Rung::new(), false, &Found::default(), now);
        assert_eq!((say.len(), rung.len()), (0, 0));
        let (say, rung) = ring(&s, &limits, rung, true, &Found::default(), now);
        assert_eq!(say.len(), 1, "room again");
        let (say, _) = ring(&s, &limits, rung, true, &Found::default(), now);
        assert!(say.is_empty(), "said once");
    }

    #[test]
    fn with_no_room_a_stretch_that_is_over_still_ends() {
        let now = DateTime::<Utc>::UNIX_EPOCH + Duration::days(20_000);
        let told = Told {
            task: "task:r/1".into(),
            at: now,
        };
        let rung = Rung::from([("agent:h/s/gone".to_string(), told)]);
        let limits = |_: Option<&str>| LeadLimits::default();
        let (say, rung) = ring(
            &State::default(),
            &limits,
            rung,
            false,
            &Found::default(),
            now,
        );
        assert_eq!((say.len(), rung.len()), (0, 0));
    }

    #[test]
    fn a_gone_lead_is_rung_at_once_then_after_a_term_then_daily_and_all_in_one_tell() {
        let at =
            |m: i64| DateTime::<Utc>::UNIX_EPOCH + Duration::days(20_000) + Duration::minutes(m);
        let project = || Lost::Project("shop".into());
        let goal = || Lost::Goal("goal:shop/pay".into());
        let gone = || {
            BTreeMap::from([
                ("agent:h/s/old".to_string(), vec![project(), goal()]),
                (
                    "agent:h/s/older".to_string(),
                    vec![Lost::Goal("goal:shop/fast".into())],
                ),
            ])
        };
        // Several that were gone before the first look are one tell.
        let (say, rung) = missing(gone(), Missing::new(), at(0));
        let say = say.unwrap();
        for part in [
            "old is gone and still leads project shop (`agent-fleet role <agent> --leads shop`), goal goal:shop/pay (`agent-fleet goal give goal:shop/pay <agent>`)",
            "older is gone and still leads goal goal:shop/fast",
            "do not ask the person",
        ] {
            assert!(say.contains(part), "{say}");
        }
        let (say, rung) = missing(gone(), rung, at(9));
        assert_eq!(say, None);
        let (say, rung) = missing(gone(), rung, at(10));
        assert!(say.is_some(), "after the term");
        let (say, rung) = missing(gone(), rung, at(10 + 24 * 60 - 1));
        assert_eq!(say, None);
        let (say, rung) = missing(gone(), rung, at(10 + 24 * 60));
        assert!(say.is_some(), "a day later");
        // Back, or replaced: nothing, and going again is new.
        let (say, rung) = missing(BTreeMap::new(), rung, at(2000));
        assert_eq!((say, rung.len()), (None, 0));
        let (say, _) = missing(gone(), rung, at(2001));
        assert!(say.is_some());
    }

    #[test]
    fn a_ledger_that_does_not_parse_is_started_anew() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("lead_advice.json");
        assert_eq!(read::<Ledger>(&file).unwrap(), (Ledger::new(), false));
        std::fs::write(&file, "{not json").unwrap();
        assert_eq!(read::<Ledger>(&file).unwrap(), (Ledger::new(), true));
    }
}
