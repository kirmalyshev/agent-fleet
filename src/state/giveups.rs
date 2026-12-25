//! A give-up asked of another host (#1830): `giveup.requested` and the one `giveup.result` the
//! tree's host answers with. Whether the asker may is that host's to judge, on its own record.

use super::*;
use crate::event::{ActorKind, GiveupRequested, GiveupResult};

/// How many requests the state remembers; the oldest go first (the key is a ULID).
pub const MAX_GIVEUPS: usize = 64;

/// A give-up asked of a host, keyed in `State.giveups` by its `giveup.requested` event id.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Giveup {
    pub request: GiveupRequested,
    pub by: String,
    pub by_kind: ActorKind,
    pub since: DateTime<Utc>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<GiveupResult>,
}

impl State {
    pub(super) fn fold_giveups(&mut self, e: &Event, k: &Known) {
        match k {
            Known::GiveupRequested(d) => {
                self.giveups.insert(
                    e.id.clone(),
                    Giveup {
                        request: d.clone(),
                        by: e.actor.id.clone(),
                        by_kind: e.actor.kind,
                        since: e.ts,
                        result: None,
                    },
                );
                while self.giveups.len() > MAX_GIVEUPS {
                    self.giveups.pop_first();
                }
            }
            // Only the host it names answers, and only once.
            Known::GiveupResult(d) => {
                if let Some(re) = &e.re
                    && let Some(g) = self.giveups.get_mut(re)
                    && g.result.is_none()
                    && e.actor.id == format!("host:{}", g.request.host)
                {
                    g.result = Some(d.clone());
                }
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::event::{Actor, Envelope};

    #[test]
    fn a_give_up_is_answered_once_by_the_host_it_names() {
        let ev = |kind: ActorKind, by: &str, k: Known| {
            let actor = Actor {
                kind,
                id: by.into(),
            };
            Envelope::new(actor, "p", k).into_event()
        };
        let mut s = State::default();
        let request = GiveupRequested {
            host: "h".into(),
            path: "/w/a".into(),
        };
        let asked = Known::GiveupRequested(request);
        s.apply(&ev(ActorKind::Agent, "agent:other/s/lead", asked));
        let id = s.giveups.keys().next().unwrap().clone();
        for (by, text) in [("host:other", "no"), ("host:h", "yes"), ("host:h", "again")] {
            let answer = GiveupResult {
                ok: true,
                text: text.into(),
            };
            let mut e = ev(ActorKind::Host, by, Known::GiveupResult(answer));
            e.re = Some(id.clone());
            s.apply(&e);
        }
        assert_eq!(s.giveups[&id].result.as_ref().unwrap().text, "yes");
    }
}
