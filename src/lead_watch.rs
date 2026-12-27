//! The host's pass that says `lead_advice::advice` (#2009): a tell to the coordinator and to the
//! overloaded lead for each new verdict on it: a verdict is said once in a case, which ends when
//! the lead has been inside its limits for `SAME_CASE`. Only the host of the root coordinator
//! says it. What was said stands in `lead_advice.json` in the data dir.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;
use std::time::Instant;

use chrono::{DateTime, Duration, Utc};
use serde::{Deserialize, Serialize};

use crate::event::{Known, MsgSent};
use crate::fleet_config::LeadLimits;
use crate::host::Host;
use crate::lead_advice::{Advice, Verdict};
use crate::state::State;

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
fn read(file: &Path) -> std::io::Result<(Ledger, bool)> {
    let text = match std::fs::read_to_string(file) {
        Ok(text) => text,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(Default::default()),
        Err(err) => return Err(err),
    };
    Ok(match serde_json::from_str(&text) {
        Ok(ledger) => (ledger, false),
        Err(err) => {
            eprintln!("agent-fleet host: {}: {err}; started anew", file.display());
            (Ledger::default(), true)
        }
    })
}

/// Whether any host has room for another agent, by what `room` reads.
pub(crate) fn has_room(s: &State, now: DateTime<Utc>) -> bool {
    let rooms = crate::room::room(s, &Default::default(), now);
    rooms.is_empty() || rooms.iter().any(|r| r.heavy + r.light > 0)
}

/// What is advised now, by this machine's `[lead_limits]`; a config that does not read is said
/// and the defaults stand.
pub(crate) fn advised(s: &State, config_dir: Option<&Path>) -> Vec<Advice> {
    let limits = match config_dir.map(crate::fleet_config::lead_limits) {
        Some(Ok(l)) => l,
        Some(Err(err)) => {
            eprintln!("agent-fleet: {err:#}");
            Default::default()
        }
        None => Default::default(),
    };
    let of = |r: Option<&str>| {
        r.and_then(|r| limits.iter().find(|(k, _)| k.eq_ignore_ascii_case(r)))
            .map_or_else(LeadLimits::default, |(_, l)| *l)
    };
    let now = Utc::now();
    crate::lead_advice::advice(s, &of, has_room(s, now), now)
}

pub(crate) async fn serve(host: &Arc<Host>, s: &State, seen: &mut Seen) {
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
    let file = host.cfg.data_dir.join("lead_advice.json");
    let (before, anew) = match read(&file) {
        Ok(read) => read,
        Err(err) => return eprintln!("agent-fleet host: {}: {err}", file.display()),
    };
    let due = advised(s, host.cfg.config_dir.as_deref());
    let now = Utc::now();
    let (say, after) = plan(due, before.clone(), now);
    // Saved first: a pass that cannot remember what it said says nothing.
    if anew || after != before {
        let tmp = file.with_extension("json.tmp");
        let saved = serde_json::to_vec_pretty(&after)
            .map_err(std::io::Error::other)
            .and_then(|b| std::fs::write(&tmp, b))
            .and_then(|()| std::fs::rename(&tmp, &file));
        if let Err(err) = saved {
            return eprintln!("agent-fleet host: {}: {err}", file.display());
        }
    }
    for a in say {
        let mut to = vec![root.to_string()];
        if a.lead != root {
            to.push(a.lead.clone());
        }
        for to in to {
            host.publish(host.presence(Known::MsgSent(MsgSent {
                to,
                kind: ADVICE.into(),
                reference: format!("leads:{}", crate::agent_id::short(&a.lead)),
                text: a.text(),
                closes: Vec::new(),
                group: None,
            })))
            .await;
        }
    }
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
    fn a_ledger_that_does_not_parse_is_started_anew() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("lead_advice.json");
        assert_eq!(read(&file).unwrap(), (Ledger::new(), false));
        std::fs::write(&file, "{not json").unwrap();
        assert_eq!(read(&file).unwrap(), (Ledger::new(), true));
    }
}
