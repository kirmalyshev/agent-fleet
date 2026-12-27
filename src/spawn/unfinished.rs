//! The handoffs nobody is left to finish (#2698). Here and not in `host`, which `finish_up`
//! is built on.

use chrono::Utc;

use crate::handoff::{Handoff, NameMove};
use crate::host::{FINISH_HOLDS, Host};
use crate::state::State;

impl Host {
    /// The handoffs of this host whose replaced agent is still up with nobody left to finish
    /// them (#2698): the host died after the ok, or the hub had not shown the ok when the spawn
    /// asked. Each gets its spawn's own finish, once.
    pub(crate) async fn handoffs_left(&self, state: &State) {
        let now = Utc::now();
        for sp in state.spawns.values() {
            let r = &sp.request;
            let Handoff::Replaced {
                by,
                old_closed: false,
                name,
            } = &sp.handoff
            else {
                continue;
            };
            // A successor that takes the name is finished by its succession.
            if matches!(name, NameMove::Due)
                || r.host != self.cfg.host
                || r.session != self.cfg.session
            {
                continue;
            }
            let Some((id, successor)) = state.spawn_entry_of(by) else {
                continue;
            };
            let Some(ok) = successor.answered() else {
                continue;
            };
            // The spawn's own finish may still be at it, and a successor that is gone takes
            // nothing over.
            if now - ok < FINISH_HOLDS || !state.agents.contains_key(by) {
                continue;
            }
            let Some(old) = state.agents.get(&r.agent) else {
                continue;
            };
            // Started again since (an `agent.up` after the request), or given work of its own
            // since the ok: it is no longer the session that was replaced. `worked` is when it
            // was last seen working: one that asked for its own handoff is in that turn still.
            let again = old.life.as_str() > id.as_str();
            let at_work = old.worked.is_some_and(|w| w > ok + FINISH_HOLDS)
                || state.told.get(&r.agent).is_some_and(|t| *t > ok)
                || state
                    .tasks
                    .values()
                    .any(|t| t.owner() == Some(r.agent.as_str()) && t.since > ok);
            if again || at_work || !self.handoffs_tried.lock().unwrap().insert(id.clone()) {
                continue;
            }
            super::finish_up(self, successor, true).await;
        }
    }
}
