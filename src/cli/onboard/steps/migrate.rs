//! The move of a running fleet from panes into services, and back (#1901); how far it is, and its
//! table, are `super::super::shift`. What a move decides is here, ahead of what it does.

use std::collections::BTreeSet;

use crate::batch::BatchPhase;
use crate::state::{HostUpdate, State};

/// What is on its way on `host` that a gap with no hub or no host could break, one line each. A
/// move and the way back start only with none.
fn open_work(state: &State, host: &str) -> Vec<String> {
    let mut open = Vec::new();
    for spawn in state.spawns.values() {
        if spawn.request.host == host && spawn.answered().is_none() {
            open.push(format!("a spawn of {}", spawn.request.agent));
        }
    }
    for retire in state.retires.values() {
        if retire.request.host == host && retire.open() {
            open.push(format!("a retire of {}", retire.request.agent));
        }
    }
    for restart in state.restarts.values() {
        if restart.request.host == host && restart.result.is_none() {
            open.push(format!("a restart of {}", restart.request.agent));
        }
    }
    for merge in state.merges.values() {
        if merge.request.host == host && merge.result.is_none() {
            open.push("a merge".to_string());
        }
    }
    for batch in state.batches.values() {
        if !matches!(batch.phase, BatchPhase::Done | BatchPhase::Stopped { .. }) {
            open.push(format!("a batch merge of {}", batch.repo));
        }
    }
    for update in state.updates.values() {
        let asked = update.host.as_deref().is_none_or(|h| h == host);
        if asked && matches!(update.results.get(host), None | Some(HostUpdate::Asked)) {
            open.push("a self-update".to_string());
        }
    }
    open
}

/// The names, and never a value, of the variables a running process has otherwise than a unit
/// would give it: what the person is told before they say yes.
fn differing(process: &[(String, String)], unit: &[(String, String)]) -> Vec<String> {
    let process: BTreeSet<_> = process.iter().collect();
    let unit: BTreeSet<_> = unit.iter().collect();
    let names: BTreeSet<&String> = process
        .symmetric_difference(&unit)
        .map(|(k, _)| k)
        .collect();
    names.into_iter().cloned().collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::event::RetireRequested;
    use crate::state::Retire;

    fn retire(host: &str) -> Retire {
        let request = RetireRequested {
            agent: format!("agent:{host}/s/a"),
            host: host.into(),
            decide: None,
            rule: None,
            replace_lead: None,
        };
        Retire::requested(
            request,
            "host:h".into(),
            "p".into(),
            chrono::Utc::now(),
            None,
        )
    }

    #[test]
    fn only_work_still_open_on_this_host_holds_a_move() {
        let mut state = State::default();
        assert!(open_work(&state, "h").is_empty());
        state.retires.insert("1".into(), retire("elsewhere"));
        let done = retire("h").answered(crate::event::RetireOutcome::Retired);
        state.retires.insert("2".into(), done);
        assert!(open_work(&state, "h").is_empty());
        state.retires.insert("3".into(), retire("h"));
        assert_eq!(open_work(&state, "h"), ["a retire of agent:h/s/a"]);
    }

    #[test]
    fn the_variables_that_differ_are_named_and_their_values_are_not() {
        let of = |all: &[(&str, &str)]| -> Vec<(String, String)> {
            all.iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect()
        };
        let process = of(&[("A", "1"), ("B", "secret"), ("C", "3")]);
        let unit = of(&[("A", "1"), ("B", "other"), ("D", "4")]);
        assert_eq!(differing(&process, &unit), ["B", "C", "D"]);
    }
}
