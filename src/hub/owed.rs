//! The reminders of questions between agents that nobody answered (#2967): `State::owed_reminders`
//! says which are due, this writes them. The hub is the one writer, so they come once and also
//! while the machine of either agent is away; the fold reads back from the log who has heard.

use chrono::{DateTime, Utc};

use super::Hub;
use crate::event::{Actor, ActorKind, Envelope, Known};

/// The project of these tells: a question names none.
const PROJECT: &str = "fleet";

impl Hub {
    pub(super) fn remind_owed(&mut self, now: DateTime<Utc>) {
        for (question, tell) in self.state.owed_reminders(now) {
            let actor = Actor {
                kind: ActorKind::Hub,
                id: "hub".into(),
            };
            let mut e = Envelope::new(actor, PROJECT, Known::MsgSent(tell)).re(&question);
            e.ts = now;
            if let Err(why) = self.append(e.into_event()) {
                self.complain(format_args!("cannot remind of {question}: {why:?}"));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::*;
    use crate::event::MsgRead;
    use crate::store::Store;
    use serde_json::json;

    fn event(kind: ActorKind, id: &str, body: Known, at: DateTime<Utc>) -> Envelope<Known> {
        let actor = Actor {
            kind,
            id: id.into(),
        };
        let mut e = Envelope::new(actor, "p", body);
        e.ts = at;
        e
    }

    #[test]
    fn the_hub_writes_each_reminder_once_and_names_the_question() {
        const LEAD: &str = "agent:h/s/lead";
        const ASKER: &str = "agent:h/s/asker";
        let mut hub = Hub::new(Store::open(Path::new(":memory:")).unwrap()).unwrap();
        let start = Utc::now() - chrono::Duration::hours(2);
        for id in [LEAD, ASKER] {
            let up = json!({"agent": id, "host": "h", "state": "idle"});
            let up = Known::AgentUp(serde_json::from_value(up).unwrap());
            hub.append(event(ActorKind::Host, "host:h", up, start).into_event())
                .unwrap();
            let level = match id {
                LEAD => "root-coordinator",
                _ => "implementer",
            };
            let role = json!({"agent": id, "level": level, "lead": (id != LEAD).then_some(LEAD)});
            let role = Known::AgentRole(serde_json::from_value(role).unwrap());
            hub.append(event(ActorKind::Human, "human:kim", role, start).into_event())
                .unwrap();
        }
        // The life of an agent is read off its `agent.up`, written now.
        let start = Utc::now();
        let ask = json!({"to": LEAD, "kind": "QUESTION", "ref": "r", "text": "which way?"});
        let ask = Known::MsgSent(serde_json::from_value(ask).unwrap());
        let ask = event(ActorKind::Agent, ASKER, ask, start);
        let id = ask.id.clone();
        hub.append(ask.into_event()).unwrap();
        let read = Known::MsgRead(MsgRead {});
        let read = event(ActorKind::Agent, LEAD, read, start).re(&id);
        hub.append(read.into_event()).unwrap();

        for min in 0..200 {
            hub.remind_owed(start + chrono::Duration::minutes(min));
        }
        let said: Vec<(&str, &str)> = (hub.state.mail.values())
            .filter(|m| m.msg.from == "hub")
            .map(|m| (m.msg.kind.as_str(), m.msg.to.as_str()))
            .collect();
        assert_eq!(said, [("STILL-WAITING", LEAD), ("UNANSWERED", ASKER)]);
        assert!(hub.state.owed[&id].chase.told());
    }
}
