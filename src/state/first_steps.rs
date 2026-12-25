//! The *First steps* of an empty board (#1899): each is ticked by the log and stays ticked. The
//! board shows the list until all four are, and a fleet that works already never sees it: its
//! log has them.

use serde::{Deserialize, Serialize};

use super::State;
use crate::event::{Body, Event, Known, Level};

#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema,
)]
#[serde(default)]
pub struct FirstSteps {
    /// A host has reported.
    pub machine: bool,
    /// A host serves a repository.
    pub repository: bool,
    /// An agent has held the root-coordinator role while up.
    pub coordinator: bool,
    /// The fleet has started an agent that is not the coordinator.
    pub agent: bool,
}

impl State {
    /// After `e` is folded.
    pub(super) fn note_first_steps(&mut self, e: &Event) {
        match &e.body {
            Body::Known(Known::HostHealth(d)) => {
                self.first_steps.machine = true;
                self.first_steps.repository |= !d.repos.is_empty();
            }
            Body::Known(Known::SpawnResult(d)) if d.ok => {
                let level = e.re.as_ref().and_then(|re| self.spawns.get(re));
                self.first_steps.agent |=
                    level.is_some_and(|s| s.request.level != Some(Level::RootCoordinator));
            }
            _ => {}
        }
        if !self.first_steps.coordinator {
            self.first_steps.coordinator = self.coordinator().is_some();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::event::ActorKind;
    use crate::state::tests::{ev, role, spawn_req_ev, spawn_result_ev, up_ev};

    fn health(repos: &[&str]) -> Event {
        let data = serde_json::json!({
            "host": "h", "disk_free": 1, "disk_total": 2, "agents": 0, "repos": repos,
        });
        let d = serde_json::from_value(data).unwrap();
        ev(ActorKind::Host, Known::HostHealth(Box::new(d))).into_event()
    }

    fn steps(s: &State) -> [bool; 4] {
        let f = s.first_steps;
        [f.machine, f.repository, f.coordinator, f.agent]
    }

    #[test]
    fn each_step_is_ticked_by_the_log_and_stays() {
        let mut s = State::default();
        s.apply(&health(&[]));
        assert_eq!(steps(&s), [true, false, false, false]);
        s.apply(&health(&["o/r"]));
        let root = "agent:h/s/coordinator";
        s.apply(&up_ev(root));
        s.apply(&role(root, Level::RootCoordinator));
        assert_eq!(steps(&s), [true, true, true, false]);

        // The coordinator the host starts is no first agent.
        let mut req = spawn_req_ev(root, None);
        if let Body::Known(Known::SpawnRequested(r)) = &mut req.body {
            r.level = Some(Level::RootCoordinator);
        }
        s.apply(&req);
        s.apply(&spawn_result_ev(&req, root, true, None));
        assert!(!s.first_steps.agent);

        let failed = spawn_req_ev("agent:h/s/a", None);
        s.apply(&failed);
        s.apply(&spawn_result_ev(&failed, "agent:h/s/a", false, Some("no")));
        assert!(!s.first_steps.agent);
        let req = spawn_req_ev("agent:h/s/b", None);
        s.apply(&req);
        s.apply(&spawn_result_ev(&req, "agent:h/s/b", true, None));
        assert_eq!(steps(&s), [true; 4]);

        // The board is sent them, and a snapshot of an older build reads as none.
        let board = s.board_projection(chrono::Utc::now(), false);
        assert_eq!(board.first_steps, s.first_steps);
        let old: FirstSteps = serde_json::from_str("{}").unwrap();
        assert_eq!(old, FirstSteps::default());
    }
}
