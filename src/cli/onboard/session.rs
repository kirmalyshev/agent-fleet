//! The herdr session of a fleet `setup` makes, and why a coordinator does not start in one
//! (#2180). herdr's names are one per session, so two fleets cannot share the name
//! `coordinator`; and a host lists every agent of its session, whichever fleet started it.

use anyhow::{Context, Result};
use serde_json::{Value, json};

use crate::client::DEFAULT_INSTANCE;
use crate::fleet_config::MuxKind;
use crate::mux::{Mux, herdr_call};
use crate::state::State;

/// The session `setup` works in: the one asked for, else the one on record, else the one the
/// fleet's coordinator runs in (a fleet built by hand has no record), else for a named fleet on
/// herdr one of its own name, else the one this command runs in.
pub(super) fn of(
    asked: Option<&str>,
    record: &str,
    running: Option<&str>,
    kind: MuxKind,
    instance: &str,
    here: Option<String>,
) -> String {
    let own = (kind == MuxKind::Herdr && instance != DEFAULT_INSTANCE).then(|| instance.into());
    asked
        .map(str::to_string)
        .or_else(|| Some(record.to_string()).filter(|s| !s.is_empty()))
        .or_else(|| running.map(str::to_string))
        .or(own)
        .or(here)
        .unwrap_or_else(|| match kind {
            MuxKind::Herdr => "default".into(),
            _ => "fleet".into(),
        })
}

/// The other fleet whose coordinator is among the agents herdr lists. `at` is the start of this
/// session's agent ids, `ours` this fleet's coordinator, `mine` the pane `setup` made for it.
fn holder<'a>(
    listed: &Value,
    at: &str,
    ours: Option<&str>,
    mine: Option<&str>,
    others: &'a [(String, State)],
) -> Option<&'a str> {
    let agents = listed["agents"].as_array()?;
    others.iter().find_map(|(fleet, state)| {
        let id = state.coordinator().filter(|id| Some(*id) != ours)?;
        let name = id.strip_prefix(at)?;
        agents
            .iter()
            .any(|a| a["name"] == name && a["pane_id"].as_str() != mine)
            .then_some(fleet.as_str())
    })
}

/// Which other fleet of this machine holds its coordinator in the session `mux` is on.
pub(super) async fn held_by(
    mux: &Mux,
    at: &str,
    ours: Option<&str>,
    mine: Option<&str>,
    others: &[(String, State)],
) -> Result<Option<String>> {
    let listed = herdr_call(mux, "agent.list", json!({}))
        .await
        .context("list the session's agents")?;
    Ok(holder(&listed, at, ours, mine, others).map(str::to_string))
}

/// Whether `id` is an agent this fleet only sees: another one of this machine gave it a role or
/// started it, and this one did neither.
pub(super) fn another_fleets(id: &str, ours: &State, others: &[(String, State)]) -> bool {
    let holds = |s: &State| s.roles.contains_key(id) || crate::state::find_spawn(s, id).is_some();
    !holds(ours) && others.iter().any(|(_, s)| holds(s))
}

/// Whether a failed start says that the name is taken: no waiting mends that.
pub(super) fn name_taken(error: &str) -> bool {
    error.contains("agent_name_taken")
}

/// Why the coordinator's start failed, in plain words: `error` may carry herdr's JSON.
pub(super) fn why(error: &str, session: &str) -> String {
    if name_taken(error) {
        return format!(
            "another agent in the herdr session `{session}` already has the name `coordinator`: \
             end that agent, or move this fleet to another session (`agent-fleet setup --remove`, \
             then `agent-fleet setup --session <name>`)"
        );
    }
    let said = error.find("{\"error\"").and_then(|at| {
        let mut values = serde_json::Deserializer::from_str(&error[at..]).into_iter::<Value>();
        let value = values.next()?.ok()?;
        value["error"]["message"].as_str().map(str::to_string)
    });
    said.unwrap_or_else(|| {
        let lines = || error.lines().map(str::trim).filter(|l| !l.is_empty());
        let line = lines()
            .find_map(|l| l.strip_prefix("Error: "))
            .or_else(|| lines().next_back());
        line.unwrap_or("it gave no reason").to_string()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_named_fleet_gets_a_session_of_its_own_and_a_made_one_keeps_its_record() {
        let here = || Some("work".to_string());
        let herdr =
            |asked, record, instance| of(asked, record, None, MuxKind::Herdr, instance, here());
        assert_eq!(herdr(None, "", "garden"), "garden");
        assert_eq!(herdr(None, "default", "garden"), "default");
        assert_eq!(herdr(Some("tea"), "default", "garden"), "tea");
        assert_eq!(herdr(None, "", "default"), "work");
        assert_eq!(
            of(None, "", None, MuxKind::Herdr, "default", None),
            "default"
        );
        assert_eq!(of(None, "", None, MuxKind::Tmux, "garden", None), "fleet");
        let running = |asked, record| {
            of(
                asked,
                record,
                Some("walk"),
                MuxKind::Herdr,
                "garden",
                here(),
            )
        };
        assert_eq!(running(None, ""), "walk");
        assert_eq!(running(None, "tea"), "tea");
        assert_eq!(running(Some("tea"), ""), "tea");
    }

    fn fleet_of(coordinator: &str) -> (String, State) {
        let mut s = State::default();
        let role = json!({ "level": "root-coordinator", "lead": null, "domain": null,
                           "by": coordinator, "since": "2026-11-01T00:00:00Z" });
        s.roles
            .insert(coordinator.into(), serde_json::from_value(role).unwrap());
        let at = "2026-11-01T00:00:00Z";
        let agent =
            json!({ "host": "h", "kind": null, "pane": null, "state": "idle", "since": at });
        s.agents
            .insert(coordinator.into(), serde_json::from_value(agent).unwrap());
        ("default".into(), s)
    }

    #[test]
    fn another_fleets_listed_coordinator_holds_the_session() {
        let id = "agent:h/s/coordinator";
        let others = [fleet_of(id)];
        let listed = json!({ "agents": [{ "name": "coordinator", "pane_id": "w1:p1" }] });
        let held = |at, ours, mine| holder(&listed, at, ours, mine, &others);
        assert_eq!(held("agent:h/s/", None, None), Some("default"));
        assert_eq!(held("agent:h/t/", None, None), None, "another session");
        assert_eq!(held("agent:h/s/", Some(id), None), None, "ours");
        assert_eq!(held("agent:h/s/", None, Some("w1:p1")), None, "our pane");
        let gone = json!({ "agents": [] });
        assert_eq!(holder(&gone, "agent:h/s/", None, None, &others), None);
        assert!(another_fleets(id, &State::default(), &others));
        assert!(!another_fleets(id, &others[0].1, &others));
        assert!(!another_fleets(
            "agent:h/s/by-hand",
            &State::default(),
            &others
        ));
    }

    #[test]
    fn a_failed_start_is_told_in_plain_words() {
        let taken = "claude failed 3 times (exit status: 1: {\"error\":{\"code\":\
                     \"agent_name_taken\",\"message\":\"agent name coordinator is already \
                     used\"},\"id\":\"cli:agent:start\"}); w1:p1 is at its shell";
        assert!(name_taken(taken));
        let said = why(taken, "default");
        assert!(
            said.contains("already has the name `coordinator`"),
            "{said}"
        );
        assert!(!said.contains('{'), "{said}");
        let busy = "failed ({\"error\":{\"code\":\"x\",\"message\":\"no shell there\"}}); more";
        assert_eq!(why(busy, "s"), "no shell there");
        let plain = "agent-fleet: no cursor profile\nError: claude is not on PATH\n";
        assert_eq!(why(plain, "s"), "claude is not on PATH");
    }
}
