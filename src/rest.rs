//! The end of the word that an agent rests on purpose (#2576, `State::kept`): what the hub writes
//! at its time, and how long the hosts leave that ring to the hub.

use chrono::{DateTime, Duration, Utc};

use crate::agent_id::short;
use crate::event::{
    Actor, ActorKind, AgentState, BlockerResolved, Envelope, Event, Known, MsgSent,
};
use crate::idle_state::Ring;
use crate::state::{Blocker, State, find_spawn};

/// How long after the time of a word a host leaves its `IDLE` to the hub, which looks each minute
/// and says whose word ended. A hub that has no such look costs the lead this much.
const HUBS: Duration = Duration::minutes(5);

/// Whether the hub is about to say that the rest of `id` ended.
pub(crate) fn hub_rings(s: &State, id: &str, now: DateTime<Utc>) -> bool {
    let of = |b: &&Blocker| b.agent.as_deref() == Some(id);
    s.blockers.values().filter(of).any(|b| {
        let end = b.quiet_until();
        end <= now && now - end < HUBS
    })
}

/// What the hub writes for the words past their time at `now`: each is resolved, and the lead of
/// an agent that is at rest hears it once. All of it goes into the log in one commit: a word
/// resolved without its ring would be told by nobody.
pub(crate) fn ended(s: &State, now: DateTime<Utc>) -> Vec<Event> {
    let mut out = Vec::new();
    for (id, b) in &s.blockers {
        let Some(agent) = &b.agent else { continue };
        if now < b.quiet_until() {
            continue;
        }
        let project = find_spawn(s, agent).map_or("default", |sp| &sp.project);
        let mut write = |body: Known, re: Option<&str>| {
            let hub = Actor {
                kind: ActorKind::Hub,
                id: "hub".into(),
            };
            let mut e = Envelope::new(hub, project, body);
            e.re = re.map(str::to_string);
            e.ts = now;
            out.push(e.into_event());
        };
        write(
            Known::BlockerResolved(BlockerResolved {
                note: Some("its time is over".into()),
            }),
            Some(id),
        );
        if let Some(to) = told(s, agent, b, now) {
            write(
                Known::MsgSent(MsgSent {
                    to,
                    // Remembered as a host's ring is, so the host sends no second.
                    kind: "IDLE".into(),
                    reference: agent.clone(),
                    text: text(agent, b),
                    closes: Vec::new(),
                    group: None,
                    answer_by: None,
                }),
                None,
            );
        }
    }
    out
}

/// Who hears that the word `b` on `agent` ended: nobody while the agent works or is not up, when
/// a later word keeps it, or when a host has rung it since.
fn told(s: &State, agent: &str, b: &Blocker, now: DateTime<Utc>) -> Option<String> {
    let up = s.agents.get(agent)?;
    let rung = s
        .idle
        .get(agent)
        .is_some_and(|e| matches!(e.ring(), Ring::Idle { at } if *at >= b.quiet_until()));
    if up.state == AgentState::Working || rung || s.kept(agent, now).is_some() {
        return None;
    }
    let to = crate::doctor::escalate(s, agent)?;
    (!s.outside_tree(to)).then(|| to.to_string())
}

fn text(agent: &str, b: &Blocker) -> String {
    let name = short(agent);
    format!(
        "{name}: its rest \"{}\" (set by {}) ended at {}. Give it work, or keep it with \
         `agent-fleet wait --of {name} \"<why>\" --until <time>`; else the cleanup may take it",
        b.what,
        short(&b.by),
        b.rests_until()
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::event::Body;
    use serde_json::{Value, json};

    const LEAD: &str = "agent:h/s/lead";
    const W: &str = "agent:h/s/w";

    fn at(m: i64) -> DateTime<Utc> {
        DateTime::UNIX_EPOCH + Duration::minutes(m)
    }

    fn put(s: &mut State, m: i64, by: &str, kind: &str, data: Value) {
        let who = by.split(':').next().unwrap();
        let e: Event =
            serde_json::from_value(json!({"id": format!("e{m:03}"), "v": 1, "ts": at(m),
            "actor": {"kind": who, "id": by}, "project": "p", "type": kind, "data": data}))
            .unwrap();
        s.apply(&e);
    }

    /// `W` under `LEAD`, both idle, kept at rest at minute 10 until minute 60.
    fn kept() -> State {
        let mut s = State::default();
        for (m, a) in [(1, LEAD), (2, W)] {
            let up = json!({"agent": a, "host": "h", "state": "idle"});
            put(&mut s, m, "host:h", "agent.up", up);
        }
        let role = json!({"agent": LEAD, "level": "root-coordinator"});
        put(&mut s, 3, "human:p", "agent.role", role);
        let role = json!({"agent": W, "level": "implementer", "lead": LEAD});
        put(&mut s, 4, "human:p", "agent.role", role);
        let word = json!({"agent": W, "what": "kept for a trial", "wake_at": at(60)});
        put(&mut s, 10, LEAD, "blocker.raised", word);
        s
    }

    /// The tells among `events`, after folding all of them.
    fn fold(s: &mut State, events: Vec<Event>) -> Vec<MsgSent> {
        let mut tells = Vec::new();
        for e in events {
            s.apply(&e);
            if let Body::Known(Known::MsgSent(m)) = e.body {
                tells.push(m);
            }
        }
        tells
    }

    fn end(s: &mut State, m: i64) -> Vec<MsgSent> {
        let events = ended(s, at(m));
        fold(s, events)
    }

    #[test]
    fn a_word_past_its_time_is_resolved_and_told_to_the_lead_once() {
        let mut s = kept();
        assert!(ended(&s, at(59)).is_empty());
        let events = ended(&s, at(60));
        assert!(matches!(
            events[0].body,
            Body::Known(Known::BlockerResolved(_))
        ));
        let tells = fold(&mut s, events);
        let [m] = &tells[..] else { panic!("{tells:?}") };
        assert_eq!((m.to.as_str(), m.kind.as_str()), (LEAD, "IDLE"));
        assert_eq!(m.reference, W);
        let begins = "w: its rest \"kept for a trial\" (set by lead) ended at 1970-01-01T01:00Z.";
        assert!(m.text.starts_with(begins), "{}", m.text);
        assert!(s.blockers.is_empty());
        assert!(ended(&s, at(61)).is_empty());
    }

    #[test]
    fn a_word_that_names_no_time_ends_after_seven_days() {
        let mut s = kept();
        put(
            &mut s,
            20,
            LEAD,
            "blocker.raised",
            json!({"agent": W, "what": "w"}),
        );
        let week = 7 * 24 * 60 + 20;
        assert!(ended(&s, at(week - 1)).is_empty());
        assert_eq!(end(&mut s, week).len(), 1);
    }

    #[test]
    fn the_lead_is_not_told_of_an_agent_that_works_or_was_rung_or_is_gone() {
        let works = |s: &mut State| {
            let to = json!({"agent": W, "state": "working"});
            put(s, 50, "host:h", "agent.state", to);
        };
        let rung = |s: &mut State| {
            let ring = json!({"to": LEAD, "kind": "IDLE", "ref": W, "text": "w idle"});
            put(s, 65, "host:h", "msg.sent", ring);
        };
        for change in [&works as &dyn Fn(&mut State), &rung] {
            let mut s = kept();
            change(&mut s);
            let events = ended(&s, at(66));
            assert_eq!(events.len(), 1);
            assert!(fold(&mut s, events).is_empty());
            assert!(s.blockers.is_empty(), "the word ends all the same");
        }
        let mut s = kept();
        put(&mut s, 50, "host:h", "agent.down", json!({"agent": W}));
        assert!(end(&mut s, 66).is_empty());
        assert!(s.blockers.is_empty());
        // A lead outside the fleet tree is rung by nobody on the fleet's own initiative.
        let mut s = kept();
        s.roles.get_mut(LEAD).unwrap().level = crate::event::Level::DomainLead;
        assert!(end(&mut s, 66).is_empty());
        // Rung before it was kept: what ends now is news.
        let mut s = kept();
        let word = s.blockers.pop_first().unwrap();
        let ring = json!({"to": LEAD, "kind": "IDLE", "ref": W, "text": "w idle"});
        put(&mut s, 9, "host:h", "msg.sent", ring);
        s.blockers.insert(word.0, word.1);
        assert_eq!(end(&mut s, 60).len(), 1);
    }

    /// A state of an older binary may hold two words on one agent.
    #[test]
    fn an_older_word_ends_silently_while_a_later_one_keeps_the_agent() {
        let mut s = kept();
        let older = s.blockers.clone();
        let word = json!({"agent": W, "what": "longer", "wake_at": at(90)});
        put(&mut s, 20, LEAD, "blocker.raised", word);
        s.blockers.extend(older);
        assert!(end(&mut s, 60).is_empty());
        assert_eq!(s.kept(W, at(60)).unwrap().1.what, "longer");
    }

    #[test]
    fn a_host_leaves_the_ring_to_the_hub_for_five_minutes() {
        let s = kept();
        let rings = |m| hub_rings(&s, W, at(m));
        assert_eq!([59, 60, 64, 65].map(rings), [false, true, true, false]);
        assert!(!hub_rings(&s, LEAD, at(60)));
    }
}
