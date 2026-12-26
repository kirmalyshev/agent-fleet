//! The move of a running fleet from panes into services, and back (#1901); how far it is, and its
//! table, are `super::super::shift`. What a move decides is here, ahead of what it does.

use std::collections::BTreeSet;

use super::super::made::Role;
use super::super::shift::Consent;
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

/// What a move would do, as the one question before it says it.
struct Ask<'a> {
    consent: &'a Consent,
    /// The panes that close.
    panes: &'a [Role],
    /// Lingering is off, and the move turns it on.
    linger: bool,
    /// Names only: [`differing`].
    differs: &'a [String],
    /// Repositories a service could not read.
    unreadable: &'a [String],
}

impl Ask<'_> {
    /// The lines above the yes or no.
    fn lines(&self) -> Vec<String> {
        let mut lines = vec!["The hub and the host move into services:".to_string()];
        for name in self.consent.units.keys() {
            lines.push(format!("  {name} is made, and starts with the computer"));
        }
        for (role, process) in &self.consent.processes {
            let (role, pid) = (role.name(), process.pid);
            lines.push(format!("  the {role} that runs now (pid {pid}) is stopped"));
        }
        for role in self.panes {
            lines.push(format!("  the {}'s pane is closed", role.name()));
        }
        if self.linger {
            lines.push(
                "  lingering is turned on: your services, other ones too, start with the computer"
                    .to_string(),
            );
        }
        if !self.differs.is_empty() {
            lines.push(format!(
                "  these variables are other in a service than in the running programs: {}",
                self.differs.join(", ")
            ));
        }
        for repo in self.unreadable {
            lines.push(format!(
                "  a service cannot read {repo}: the host could then not fetch it"
            ));
        }
        lines.push("No agent is ended or started again.".to_string());
        lines
    }
}

#[cfg(test)]
mod tests {
    use super::super::super::made::Proven;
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
    fn the_question_names_everything_the_move_does() {
        let started = chrono::DateTime::from_timestamp(1, 0).unwrap();
        let consent = Consent {
            units: [("agent-fleet-hub.service".to_string(), String::new())].into(),
            processes: vec![(Role::Hub, Proven { pid: 7, started })],
        };
        let mut ask = Ask {
            consent: &consent,
            panes: &[Role::Hub],
            linger: false,
            differs: &[],
            unreadable: &[],
        };
        let plain = ask.lines().join("\n");
        assert!(plain.contains("agent-fleet-hub.service is made"), "{plain}");
        assert!(plain.contains("(pid 7) is stopped"), "{plain}");
        assert!(plain.contains("the hub's pane is closed"), "{plain}");
        assert!(!plain.contains("lingering") && !plain.contains("variables"));
        let (differs, unreadable) = (vec!["B".to_string()], vec!["o/r".to_string()]);
        (ask.linger, ask.differs, ask.unreadable) = (true, &differs, &unreadable);
        let all = ask.lines().join("\n");
        for said in [
            "lingering is turned on",
            "running programs: B",
            "cannot read o/r",
        ] {
            assert!(all.contains(said), "{said}: {all}");
        }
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
