//! Restarts: `restart.requested` and the one `restart.result` its agent's host answers with.

use super::*;
use crate::event::{ActorKind, RestartRequested, RestartResult};

/// How many answered requests the state remembers; the oldest go first (the key is a ULID).
pub const MAX_RESTARTS: usize = 64;

/// A restart asked of a host, keyed in `State.restarts` by its `restart.requested` event id.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Restart {
    pub request: RestartRequested,
    pub by: String,
    pub project: String,
    pub since: DateTime<Utc>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<RestartResult>,
}

impl State {
    /// Who may restart `agent`: a person at a shell (written as the host), the agent itself,
    /// its lead chain, or the root coordinator.
    pub fn may_restart(&self, kind: ActorKind, by: &str, agent: &str) -> bool {
        kind != ActorKind::Agent
            || by == agent
            || self.is_root(by)
            || self.chain(agent).contains(&by)
    }

    pub(super) fn fold_restarts(&mut self, e: &Event, k: &Known) {
        match k {
            Known::RestartRequested(d) => {
                if !self.may_restart(e.actor.kind, &e.actor.id, &d.agent) {
                    return;
                }
                self.restarts.insert(
                    e.id.clone(),
                    Restart {
                        request: d.clone(),
                        by: e.actor.id.clone(),
                        project: e.project.clone(),
                        since: e.ts,
                        result: None,
                    },
                );
                while self.restarts.len() > MAX_RESTARTS {
                    self.restarts.pop_first();
                }
            }
            // Only the host it names answers, and only once.
            Known::RestartResult(d) => {
                if let Some(re) = &e.re
                    && let Some(r) = self.restarts.get_mut(re)
                    && r.result.is_none()
                    && e.actor.id == format!("host:{}", r.request.host)
                {
                    r.result = Some(d.clone());
                }
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::event::{Actor, AgentRole, Envelope, Level, RestartOutcome};

    fn ev(kind: ActorKind, by: &str, k: Known) -> Event {
        Envelope::new(
            Actor {
                kind,
                id: by.into(),
            },
            "p",
            k,
        )
        .into_event()
    }

    #[test]
    fn a_restart_is_asked_by_who_may_and_answered_once_by_its_host() {
        let (a, lead, other) = ("agent:h/s/a", "agent:h/s/lead", "agent:h/s/other");
        let mut s = State::default();
        s.apply(&ev(
            ActorKind::Agent,
            lead,
            Known::AgentRole(AgentRole {
                agent: a.into(),
                level: Some(Level::Implementer),
                lead: Some(lead.into()),
                domain: None,
            }),
        ));
        let ask = |by: &str| {
            ev(
                ActorKind::Agent,
                by,
                Known::RestartRequested(RestartRequested {
                    agent: a.into(),
                    host: "h".into(),
                    mcp: Vec::new(),
                    widen: None,
                    more: None,
                }),
            )
        };
        s.apply(&ask(other));
        assert!(s.restarts.is_empty(), "no authority over a");
        for by in [a, lead] {
            s.apply(&ask(by));
        }
        assert_eq!(s.restarts.len(), 2);
        let id = s.restarts.keys().next().unwrap().clone();
        let answer = |by: &str, outcome| {
            let mut e = ev(
                ActorKind::Host,
                by,
                Known::RestartResult(RestartResult {
                    agent: a.into(),
                    outcome,
                    text: String::new(),
                }),
            );
            e.re = Some(id.clone());
            e
        };
        s.apply(&answer("host:elsewhere", RestartOutcome::Failed));
        assert!(s.restarts[&id].result.is_none());
        s.apply(&answer("host:h", RestartOutcome::Restarted));
        s.apply(&answer("host:h", RestartOutcome::Failed));
        assert_eq!(
            s.restarts[&id].result.as_ref().unwrap().outcome,
            RestartOutcome::Restarted
        );
    }
}
