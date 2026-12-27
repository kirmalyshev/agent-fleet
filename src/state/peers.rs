//! Tells to and from agents of another hub (#2570): who asked whom what, and how far it got.
//! An address there is `peer:<peer>/<name>` (`agent_id::peer_of`). No host here rings such a
//! tell: the other hub does, and reports back with `msg.delivered` and `msg.read` under the
//! actor `peer:<peer>`. One table, `PeerPhase::next`; one writer of a phase, `peer_move`.

use super::*;
use crate::agent_id::peer_of;
use crate::event::{Actor, TellKind};

/// A finished one is kept this long, as a read doorbell is.
const FINISHED_KEPT: chrono::Duration = READ_KEPT;
/// One still waited for is kept this long after its send.
pub const PEER_WAIT_KEPT: chrono::Duration = chrono::Duration::days(7);
/// Most records kept: the oldest finished go first, then the oldest.
const MAX_PEER_TELLS: usize = 500;
/// Most of a tell's text kept here: the board's every answer and each snapshot carry it, and the
/// far hub writes it. The mail and the log hold the whole text.
const PEER_TEXT: usize = 1000;

/// How far a tell across hubs got. `Answered` is final; a `Failed` one (dead-lettered or
/// dropped on the far side) can still be answered by whoever was handed it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "state", rename_all = "kebab-case")]
pub enum PeerPhase {
    Sent,
    Delivered { at: DateTime<Utc> },
    Read { at: DateTime<Utc> },
    Answered { at: DateTime<Utc> },
    Failed { at: DateTime<Utc> },
}

impl PeerPhase {
    /// The transition table: `None` refuses, so a late or repeated receipt changes nothing.
    pub fn next(&self, to: PeerPhase) -> Option<PeerPhase> {
        use PeerPhase as P;
        match (self, to) {
            (P::Sent, P::Delivered { .. })
            | (P::Sent | P::Delivered { .. }, P::Read { .. } | P::Failed { .. })
            | (
                P::Sent | P::Delivered { .. } | P::Read { .. } | P::Failed { .. },
                P::Answered { .. },
            ) => Some(to),
            _ => None,
        }
    }

    pub fn word(&self) -> &'static str {
        match self {
            Self::Sent => "sent",
            Self::Delivered { .. } => "delivered",
            Self::Read { .. } => "read",
            Self::Answered { .. } => "answered",
            Self::Failed { .. } => "failed",
        }
    }
}

/// One tell across hubs, keyed by the id of its `msg.sent`, which both hubs log. One of `from`
/// and `to` is a `peer:` address: `to` for one asked from here.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct PeerTell {
    pub from: String,
    pub to: String,
    pub kind: String,
    #[serde(rename = "ref")]
    pub reference: String,
    /// The first 16384 characters.
    pub text: String,
    pub since: DateTime<Utc>,
    pub phase: PeerPhase,
    /// The sender was told once that no answer came (`STILL-WAITING`).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub reminded: bool,
}

impl PeerTell {
    /// Asked from here, so the far side owes the receipts.
    pub fn outgoing(&self) -> bool {
        peer_of(&self.to).is_some()
    }

    /// The other hub's name.
    pub fn peer(&self) -> &str {
        peer_of(&self.to)
            .or_else(|| peer_of(&self.from))
            .unwrap_or_default()
    }

    /// A question that nobody answered yet. A report or a reply waits for none.
    pub fn unanswered(&self) -> bool {
        !matches!(self.phase, PeerPhase::Answered { .. })
            && matches!(
                TellKind::parse(&self.kind),
                TellKind::Ask | TellKind::Question | TellKind::Blocked
            )
    }

    /// When nothing more is waited for.
    fn finished(&self) -> Option<DateTime<Utc>> {
        match self.phase {
            PeerPhase::Answered { at } | PeerPhase::Failed { at } => Some(at),
            PeerPhase::Read { at } if !self.unanswered() => Some(at),
            _ => None,
        }
    }
}

/// `peer:<peer>/<name>`, with a name: an agent there, not the hub itself.
fn peer_agent(id: &str) -> Option<&str> {
    let peer = peer_of(id)?;
    id.split_once('/').filter(|(_, n)| !n.is_empty())?;
    Some(peer)
}

impl State {
    fn peer_move(&mut self, id: &str, to: PeerPhase) {
        if let Some(p) = self.peer_tells.get_mut(id)
            && let Some(next) = p.phase.next(to)
        {
            p.phase = next;
        }
    }

    /// The part of `msg.sent` that concerns another hub: a tell an agent or person here sends
    /// there, one that hub's agent sends here (written by this hub as `peer:<peer>/<name>`), an
    /// `ACK` or `ANSWER` either way, and this hub's one reminder.
    pub(super) fn peer_sent(&mut self, e: &Event, d: &MsgSent, ts: DateTime<Utc>) {
        if e.actor.kind == ActorKind::Hub
            && d.kind == STILL_WAITING
            && let Some(p) = e.re.as_ref().and_then(|re| self.peer_tells.get_mut(re))
        {
            p.reminded = true;
            return;
        }
        let out = matches!(e.actor.kind, ActorKind::Agent | ActorKind::Human)
            && peer_agent(&d.to).is_some();
        let into = e.actor.kind == ActorKind::Hub
            && peer_agent(&e.actor.id).is_some()
            && peer_of(&d.to).is_none();
        if !out && !into {
            return;
        }
        if matches!(TellKind::parse(&d.kind), TellKind::Ack | TellKind::Answer) {
            self.peer_answer(&e.actor.id, &d.to, &d.reference, e.re.as_deref(), ts);
        }
        let text = match d.text.char_indices().nth(PEER_TEXT) {
            Some((end, _)) => format!("{}…", &d.text[..end]),
            None => d.text.clone(),
        };
        self.peer_tells
            .entry(e.id.clone())
            .or_insert_with(|| PeerTell {
                from: e.actor.id.clone(),
                to: d.to.clone(),
                kind: d.kind.clone(),
                reference: d.reference.clone(),
                text,
                since: ts,
                phase: PeerPhase::Sent,
                reminded: false,
            });
    }

    /// A reply `from` → `to` answers the tell it names (`re`) among those that went the other way
    /// between the same agent here and the same hub there, else every one of them on `reference`.
    fn peer_answer(
        &mut self,
        from: &str,
        to: &str,
        reference: &str,
        named: Option<&str>,
        at: DateTime<Utc>,
    ) {
        // The agent here as it is called now; `coordinator` is its holder.
        let here = |id: &str| {
            let id = self.recipient(id).unwrap_or(id);
            self.current(id).to_string()
        };
        let between: Vec<(&String, &PeerTell)> = self
            .peer_tells
            .iter()
            .filter(|(_, p)| match peer_of(to) {
                Some(peer) => !p.outgoing() && p.peer() == peer && here(&p.to) == here(from),
                None => {
                    p.outgoing() && Some(p.peer()) == peer_of(from) && here(&p.from) == here(to)
                }
            })
            .collect();
        let one = between.iter().find(|(id, _)| Some(id.as_str()) == named);
        let answered: Vec<String> = match one {
            Some((id, _)) => vec![(*id).clone()],
            None => between
                .iter()
                .filter(|(_, p)| p.reference == reference)
                .map(|(id, _)| (*id).clone())
                .collect(),
        };
        for id in answered {
            self.peer_move(&id, PeerPhase::Answered { at });
        }
    }

    /// A `msg.delivered` or `msg.read` of a tell asked from here: it counts only from the hub
    /// it was sent to. One that showed nothing (`attempts: 0`) says it failed there.
    pub(super) fn peer_receipt(
        &mut self,
        id: &str,
        by: &Actor,
        at: DateTime<Utc>,
        shown: bool,
        read: bool,
    ) {
        let from_there = by.kind == ActorKind::Hub
            && self
                .peer_tells
                .get(id)
                .is_some_and(|p| p.outgoing() && peer_of(&by.id) == Some(p.peer()));
        if !from_there {
            return;
        }
        let phase = match (read, shown) {
            (true, _) => PeerPhase::Read { at },
            (false, true) => PeerPhase::Delivered { at },
            (false, false) => PeerPhase::Failed { at },
        };
        self.peer_move(id, phase);
    }

    /// A tell that came from another hub follows its doorbell here (`move_mail`), so the
    /// receipt this hub owes reads off one place.
    pub(super) fn peer_follow(&mut self, id: &str) {
        if self.peer_tells.get(id).is_none_or(PeerTell::outgoing) {
            return;
        }
        let phase = match self.mail.get(id).map(Mail::state) {
            Some(MailState::Delivered { at, .. }) => PeerPhase::Delivered { at: *at },
            Some(MailState::Read { at, .. }) => PeerPhase::Read { at: *at },
            Some(MailState::DeadLettered { at, .. } | MailState::Dropped { at }) => {
                PeerPhase::Failed { at: *at }
            }
            _ => return,
        };
        self.peer_move(id, phase);
    }

    /// Every tell across hubs, the unanswered first, each group oldest first.
    pub fn across(&self) -> Vec<(&String, &PeerTell)> {
        let mut v: Vec<_> = self.peer_tells.iter().collect();
        v.sort_by_key(|(id, p)| (!p.unanswered(), p.since, *id));
        v
    }

    /// Drops the records past their time by `now`, an event's `ts`, and the oldest over the cap.
    pub(super) fn prune_peer_tells(&mut self, now: DateTime<Utc>) {
        self.peer_tells.retain(|_, p| match p.finished() {
            Some(at) => now - at <= FINISHED_KEPT,
            None => now - p.since <= PEER_WAIT_KEPT,
        });
        while self.peer_tells.len() > MAX_PEER_TELLS {
            let oldest = self
                .peer_tells
                .iter()
                .min_by_key(|(id, p)| (p.finished().is_none(), p.since, *id))
                .map(|(id, _)| id.clone());
            let Some(id) = oldest else { return };
            self.peer_tells.remove(&id);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::event::*;

    const ME: &str = "agent:h/s/lead";
    const THERE: &str = "peer:b/fleet-lead";

    fn event(n: i64, kind: ActorKind, id: &str, body: Known, re: Option<&str>) -> Event {
        let actor = Actor {
            kind,
            id: id.into(),
        };
        let mut e = Envelope::new(actor, "p", body);
        e.ts = DateTime::from_timestamp(n, 0).unwrap();
        if let Some(re) = re {
            e = e.re(re);
        }
        e.into_event()
    }

    fn tell(to: &str, kind: &str, reference: &str, text: &str) -> Known {
        Known::MsgSent(MsgSent {
            to: to.into(),
            kind: kind.into(),
            reference: reference.into(),
            text: text.into(),
            closes: Vec::new(),
            group: None,
        })
    }

    fn delivered(to: &str, attempts: u32) -> Known {
        Known::MsgDelivered(MsgDelivered {
            to: to.into(),
            observed: AgentState::Working,
            rung: None,
            attempts: Some(attempts),
            ack: true,
            session: None,
            taken: false,
        })
    }

    fn up(s: &mut State) {
        let body = Known::AgentUp(AgentUp {
            agent: ME.into(),
            host: "h".into(),
            kind: None,
            state: AgentState::Idle,
            pane: None,
        });
        s.apply(&event(1, ActorKind::Host, "host:h", body, None));
    }

    fn sent(s: &mut State, n: i64, kind: &str, reference: &str) -> String {
        let e = event(
            n,
            ActorKind::Agent,
            ME,
            tell(THERE, kind, reference, "?"),
            None,
        );
        s.apply(&e);
        e.id
    }

    fn word(s: &State, id: &str) -> &'static str {
        s.peer_tells[id].phase.word()
    }

    #[test]
    fn the_phase_table_lists_every_legal_move_and_no_other() {
        let at = DateTime::from_timestamp(9, 0).unwrap();
        let all = [
            PeerPhase::Sent,
            PeerPhase::Delivered { at },
            PeerPhase::Read { at },
            PeerPhase::Answered { at },
            PeerPhase::Failed { at },
        ];
        let legal = [
            ("sent", "delivered"),
            ("sent", "read"),
            ("sent", "answered"),
            ("sent", "failed"),
            ("delivered", "read"),
            ("delivered", "answered"),
            ("delivered", "failed"),
            ("read", "answered"),
            ("failed", "answered"),
        ];
        for from in all {
            for to in all {
                let listed = legal.contains(&(from.word(), to.word()));
                assert_eq!(
                    from.next(to),
                    listed.then_some(to),
                    "{} -> {}",
                    from.word(),
                    to.word()
                );
            }
        }
    }

    #[test]
    fn a_tell_to_another_hub_is_recorded_and_no_host_here_takes_it_up() {
        let mut s = State::default();
        up(&mut s);
        let id = sent(&mut s, 2, "ASK", "o/r#1");
        assert_eq!(word(&s, &id), "sent");
        assert!(!s.mail.contains_key(&id), "nothing to ring or dead-letter");
        let blocked = sent(&mut s, 3, "BLOCKED", "o/r#2");
        assert!(s.waiting.is_empty(), "no lead here is asked: {blocked}");
        let late = DateTime::from_timestamp(3, 0).unwrap() + chrono::Duration::days(2);
        assert!(s.dead_letters("h", late).is_empty());
        assert!(s.msgs().is_empty());
    }

    #[test]
    fn receipts_from_that_hub_move_the_tell_and_others_do_not() {
        let mut s = State::default();
        up(&mut s);
        let id = sent(&mut s, 2, "ASK", "o/r#1");
        for (kind, by) in [
            (ActorKind::Hub, "peer:c"),
            (ActorKind::Agent, "peer:b"),
            (ActorKind::Host, "host:h"),
        ] {
            s.apply(&event(3, kind, by, delivered(THERE, 1), Some(&id)));
            let read = Known::MsgRead(MsgRead {});
            s.apply(&event(3, kind, by, read, Some(&id)));
            assert_eq!(word(&s, &id), "sent", "{by}");
        }
        let hub = ActorKind::Hub;
        s.apply(&event(4, hub, "peer:b", delivered(THERE, 1), Some(&id)));
        assert_eq!(word(&s, &id), "delivered");
        let read = Known::MsgRead(MsgRead {});
        s.apply(&event(5, hub, "peer:b", read, Some(&id)));
        assert_eq!(word(&s, &id), "read");
        s.apply(&event(6, hub, "peer:b", delivered(THERE, 1), Some(&id)));
        assert_eq!(word(&s, &id), "read", "a late receipt moves nothing back");

        let unrung = sent(&mut s, 7, "ASK", "o/r#2");
        s.apply(&event(8, hub, "peer:b", delivered(THERE, 0), Some(&unrung)));
        assert_eq!(word(&s, &unrung), "failed");
    }

    #[test]
    fn an_answer_from_that_hub_on_the_same_ref_answers_the_question() {
        let mut s = State::default();
        up(&mut s);
        let asked = sent(&mut s, 2, "ASK", "o/r#1");
        let other = sent(&mut s, 3, "ASK", "o/r#2");
        let hub = ActorKind::Hub;
        for (by, to, kind) in [
            ("peer:c/x", ME, "ANSWER"),
            (THERE, "agent:h/s/other", "ANSWER"),
            (THERE, ME, "INFO"),
        ] {
            s.apply(&event(4, hub, by, tell(to, kind, "o/r#1", "a"), None));
            assert_eq!(word(&s, &asked), "sent", "{by} {to} {kind}");
        }
        // Another name of that hub answers: the lead there may have been replaced.
        let answer = tell(ME, "ANSWER", "o/r#1", "a");
        let e = event(5, hub, "peer:b/next-lead", answer, None);
        s.apply(&e);
        assert_eq!(word(&s, &asked), "answered");
        assert_eq!(word(&s, &other), "sent");
        assert!(s.mail.contains_key(&e.id), "the answer is rung here");
        assert_eq!(
            s.across()
                .first()
                .map(|(id, p)| ((*id).clone(), p.unanswered())),
            Some((other, true))
        );
    }

    #[test]
    fn an_answer_that_names_its_tell_answers_that_one_alone() {
        let mut s = State::default();
        up(&mut s);
        let first = sent(&mut s, 2, "ASK", "r");
        let second = sent(&mut s, 3, "ASK", "r");
        let answer = tell(ME, "ANSWER", "r", "a");
        s.apply(&event(4, ActorKind::Hub, THERE, answer, Some(&second)));
        assert_eq!(word(&s, &first), "sent");
        assert_eq!(word(&s, &second), "answered");
    }

    #[test]
    fn a_tell_from_another_hub_settles_no_wait_and_gives_nobody_work() {
        let mut s = State::default();
        up(&mut s);
        let role = Known::AgentRole(AgentRole {
            agent: "agent:h/s/worker".into(),
            level: Some(Level::Implementer),
            lead: Some(ME.into()),
            domain: None,
        });
        s.apply(&event(2, ActorKind::Host, "host:h", role, None));
        let worker = Known::AgentUp(AgentUp {
            agent: "agent:h/s/worker".into(),
            host: "h".into(),
            kind: None,
            state: AgentState::Idle,
            pane: None,
        });
        s.apply(&event(2, ActorKind::Host, "host:h", worker, None));
        let asked = tell(ME, "ASK", "r", "?");
        s.apply(&event(3, ActorKind::Agent, "agent:h/s/worker", asked, None));
        let waits = |s: &State| {
            s.lead_load
                .waits
                .iter()
                .filter(|w| w.ended.is_none())
                .count()
        };
        assert_eq!(waits(&s), 1);
        for kind in ["ANSWER", "ACK", "DONE", "INFO"] {
            let word = tell("agent:h/s/worker", kind, "r", "w");
            s.apply(&event(4, ActorKind::Hub, THERE, word, None));
            assert_eq!(waits(&s), 1, "{kind}");
        }
        assert!(!s.told.contains_key("agent:h/s/worker"), "no new work");
    }

    #[test]
    fn a_tell_from_another_hub_follows_its_doorbell_and_a_reply_answers_it() {
        let mut s = State::default();
        up(&mut s);
        let asked = event(2, ActorKind::Hub, THERE, tell(ME, "ASK", "r", "?"), None);
        s.apply(&asked);
        let id = asked.id.clone();
        assert!(s.mail.contains_key(&id));
        s.apply(&event(
            3,
            ActorKind::Host,
            "host:h",
            delivered(ME, 1),
            Some(&id),
        ));
        assert_eq!(word(&s, &id), "delivered");
        let read = Known::MsgRead(MsgRead {});
        s.apply(&event(4, ActorKind::Agent, ME, read, Some(&id)));
        assert_eq!(word(&s, &id), "read");
        let reply = tell(THERE, "ACK", "r", "done");
        s.apply(&event(5, ActorKind::Agent, ME, reply, None));
        assert_eq!(word(&s, &id), "answered");
    }

    #[test]
    fn the_reminder_is_marked_once_and_records_leave_in_their_time() {
        let mut s = State::default();
        up(&mut s);
        let asked = sent(&mut s, 2, "ASK", "r1");
        let told = sent(&mut s, 3, "INFO", "r2");
        let reminder = tell(ME, STILL_WAITING, "r1", "no answer");
        s.apply(&event(4, ActorKind::Hub, "hub", reminder, Some(&asked)));
        assert!(s.peer_tells[&asked].reminded);
        let read = Known::MsgRead(MsgRead {});
        s.apply(&event(5, ActorKind::Hub, "peer:b", read, Some(&told)));
        let from = DateTime::from_timestamp(5, 0).unwrap();
        s.prune_peer_tells(from + FINISHED_KEPT + chrono::Duration::seconds(1));
        assert!(!s.peer_tells.contains_key(&told), "nothing more to hear");
        assert!(s.peer_tells.contains_key(&asked), "still waited for");
        s.prune_peer_tells(from + PEER_WAIT_KEPT);
        assert!(s.peer_tells.is_empty());
    }

    #[test]
    fn a_state_from_before_peer_tells_still_loads() {
        let mut v = serde_json::to_value(State::default()).unwrap();
        assert!(v.get("peer_tells").is_none(), "nothing written while empty");
        v.as_object_mut().unwrap().remove("peer_tells");
        let s: State = serde_json::from_value(v).unwrap();
        assert!(s.peer_tells.is_empty());
    }
}
