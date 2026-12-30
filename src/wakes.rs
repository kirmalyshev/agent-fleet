//! #812's acceptance count: how often the root coordinator wakes in a window of a hub log, as
//! logged and, approximately, as the #812 rules would have it (tells the new code would not
//! have created at all, such as ticks a pending digest suppresses, are still counted). Read-only, counts only: it folds the log with the
//! binary's own `State::apply` and asks the state's own routing (`lead_route`,
//! `reporting_lead`, `outcome_recipient_for_work`, `digest_bypass`) what each tell to the root
//! becomes. The digest window is replayed here, after `State::tell_digest`'s rule.

use std::collections::{BTreeMap, HashMap};

use chrono::{DateTime, Duration, Utc};
use serde::Serialize;

use crate::event::{ActorKind, Body, Event, Known, MsgSent};
use crate::state::{State, TELL_DIGEST};

/// What a tell the log sent the root becomes under #812.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Outcome {
    /// Goes to the work's live lead instead (rule a, and SLOW of rule c).
    Rerouted,
    /// Never sent: a 0 GB sweep INFO, a SLOW before 30 minutes, a task-ended FYI or the
    /// dead letter of an FYI (rules c and d).
    Dropped,
    /// Wakes the root at once: what `State::digest_bypass` lets through (rule b).
    Direct,
    /// Waits in the root's one digest per window (rule b).
    Digested,
}

#[derive(Debug, Default, Serialize, PartialEq)]
pub struct Wakes {
    /// Rings to the root the log records in the window: the wakes that happened.
    pub logged_rings: u32,
    /// Tells the log sent the root in the window (its host digests left out: their tells count).
    pub logged_tells: u32,
    pub outcomes: BTreeMap<Outcome, u32>,
    /// Per kind, what its tells to the root become.
    pub by_kind: BTreeMap<String, BTreeMap<Outcome, u32>>,
    /// Digests (or lone tells) flushed inside the window.
    pub digest_wakes: u32,
    /// Tells still held when the window ends.
    pub held_at_end: u32,
    /// The replayed root wakes: `Direct` tells plus `digest_wakes`.
    pub wakes: u32,
}

/// Counts the root's wakes over `[from, to)`. `events` is the whole log in log order: what came
/// before `from` builds the state the window starts from.
pub fn count(events: &[Event], from: DateTime<Utc>, to: DateTime<Utc>, window: Duration) -> Wakes {
    let mut s = State::default();
    let mut w = Wakes::default();
    let mut kinds: HashMap<&str, &str> = HashMap::new();
    let mut digest = Digest::default();
    let mut clock = from;
    for e in events {
        let inside = e.ts >= from && e.ts < to;
        if inside {
            // Arrival order is not time order: the clock never runs back.
            clock = clock.max(e.ts);
            w.digest_wakes += digest.flush(clock, window);
        }
        if let Body::Known(k) = &e.body {
            match k {
                Known::MsgSent(m) => {
                    if inside && let Some(o) = outcome(&s, e, m, &kinds) {
                        w.logged_tells += 1;
                        *w.outcomes.entry(o).or_default() += 1;
                        *w.by_kind
                            .entry(m.kind.clone())
                            .or_default()
                            .entry(o)
                            .or_default() += 1;
                        if o == Outcome::Digested {
                            digest.held.push(e.ts);
                            w.digest_wakes += digest.flush(clock, window);
                        }
                    }
                    kinds.insert(&e.id, &m.kind);
                }
                Known::MsgDelivered(d) if inside && d.rung.is_some() && s.is_root(&d.to) => {
                    w.logged_rings += 1;
                }
                _ => {}
            }
        }
        s.apply(e);
    }
    w.digest_wakes += digest.flush(to - Duration::milliseconds(1), window);
    w.held_at_end = digest.held.len() as u32;
    w.wakes = w.outcomes.get(&Outcome::Direct).copied().unwrap_or(0) + w.digest_wakes;
    w
}

/// The root's digest window, after `State::tell_digest`: a batch waits until `window` past the
/// later of the last digest and its oldest tell; a batch of one rings as itself and writes no
/// digest.
#[derive(Default)]
struct Digest {
    held: Vec<DateTime<Utc>>,
    last: Option<DateTime<Utc>>,
}

impl Digest {
    fn flush(&mut self, now: DateTime<Utc>, window: Duration) -> u32 {
        let Some(oldest) = self.held.iter().min().copied() else {
            return 0;
        };
        let at = self.last.map_or(oldest, |l| l.max(oldest)) + window;
        if at > now {
            return 0;
        }
        if self.held.len() > 1 {
            self.last = Some(at);
        }
        self.held.clear();
        1
    }
}

/// What the tell `m` (event `e`) becomes under #812, folded state `s` just before it; `None`
/// when it is not to the root.
fn outcome(s: &State, e: &Event, m: &MsgSent, kinds: &HashMap<&str, &str>) -> Option<Outcome> {
    let to = s.recipient(&m.to)?;
    if !s.is_root(to) || m.kind == TELL_DIGEST {
        return None;
    }
    let (from, now, kind) = (e.actor.id.as_str(), e.ts, m.kind.as_str());
    // (d) task-ended FYIs never reach the root, and an FYI's dead letter is not written.
    let fyi_letter = ["DEADLETTER", "UNREAD"].contains(&kind)
        && e.re.as_deref().and_then(|r| kinds.get(r)) == Some(&"FYI");
    if (kind == "FYI" && m.text.contains("ended by its record")) || fyi_letter {
        return Some(Outcome::Dropped);
    }
    // (c) a sweep that freed nothing sends no INFO. ponytail: read from the report's text, so a
    // sweep that freed under 0.05 GB counts as dropped too.
    if kind == "INFO" && m.text.starts_with("disk sweep (") && m.text.contains("freed 0.0 GB") {
        return Some(Outcome::Dropped);
    }
    if kind == "SLOW"
        && let Some(t) = s.tasks.get(&m.reference)
    {
        if t.assigned_at()
            .is_some_and(|a| now - a < Duration::minutes(30))
        {
            return Some(Outcome::Dropped);
        }
        if t.owner()
            .is_some_and(|o| s.reporting_lead(o, now).is_some())
        {
            return Some(Outcome::Rerouted);
        }
    }
    // (a) lead-owned outcomes go to the lead: an agent's report through `lead_route`, a host's
    // SPAWN-FAILED or HANDOFF through the work's spawn record.
    if s.lead_route(from, to, kind, &m.reference, now).is_some() {
        return Some(Outcome::Rerouted);
    }
    if e.actor.kind == ActorKind::Host
        && ["SPAWN-FAILED", "HANDOFF"].contains(&kind)
        && let Some(sp) = s
            .spawns
            .values()
            .filter(|sp| sp.request.name == m.reference || sp.request.agent == m.reference)
            .max_by_key(|sp| sp.since)
        && !s.is_root(&s.outcome_recipient_for_work(&sp.by, &sp.request.agent, now))
    {
        return Some(Outcome::Rerouted);
    }
    Some(if s.digest_bypass(from, kind, &m.reference) {
        Outcome::Direct
    } else {
        Outcome::Digested
    })
}

/// The counts as lines.
pub fn render(w: &Wakes, from: DateTime<Utc>, to: DateTime<Utc>) -> String {
    let n = |o| w.outcomes.get(&o).copied().unwrap_or(0);
    let mut out = format!(
        "root wakes {from} .. {to}\n  logged: {} rings, {} tells to the root\n  #812 replay: {} wakes ({} direct + {} digests), {} still held at the end\n  tells: {} rerouted to a lead, {} dropped, {} direct, {} digested\n  by kind (rerouted/dropped/direct/digested):\n",
        w.logged_rings,
        w.logged_tells,
        w.wakes,
        n(Outcome::Direct),
        w.digest_wakes,
        w.held_at_end,
        n(Outcome::Rerouted),
        n(Outcome::Dropped),
        n(Outcome::Direct),
        n(Outcome::Digested),
    );
    for (kind, o) in &w.by_kind {
        let g = |x| o.get(&x).copied().unwrap_or(0);
        out.push_str(&format!(
            "    {kind}: {}/{}/{}/{}\n",
            g(Outcome::Rerouted),
            g(Outcome::Dropped),
            g(Outcome::Direct),
            g(Outcome::Digested)
        ));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::event::{Actor, AgentRole, AgentState, AgentUp, Envelope, Level, MsgDelivered};

    const ROOT: &str = "agent:h/s/root";
    const WORKER: &str = "agent:h/s/w";

    fn at(min: i64) -> DateTime<Utc> {
        "2026-01-01T00:00:00Z".parse::<DateTime<Utc>>().unwrap() + Duration::minutes(min)
    }

    fn ev(n: u32, min: i64, actor: &str, kind: ActorKind, body: Known) -> Event {
        let mut e = Envelope::new(
            Actor {
                kind,
                id: actor.into(),
            },
            "p",
            body,
        )
        .into_event();
        e.id = format!("e{n:03}");
        e.ts = at(min);
        e
    }

    fn tell(n: u32, min: i64, kind: &str, text: &str) -> Event {
        ev(
            n,
            min,
            WORKER,
            ActorKind::Agent,
            Known::MsgSent(MsgSent {
                to: crate::event::COORDINATOR.into(),
                kind: kind.into(),
                reference: "o/r#1".into(),
                text: text.into(),
                closes: Vec::new(),
                group: None,
                answer_by: None,
            }),
        )
    }

    fn base() -> Vec<Event> {
        let up = |n, id: &str| {
            ev(
                n,
                -60,
                "host:h",
                ActorKind::Host,
                Known::AgentUp(AgentUp {
                    agent: id.into(),
                    host: "h".into(),
                    kind: None,
                    state: AgentState::Idle,
                    pane: None,
                }),
            )
        };
        vec![
            up(1, ROOT),
            up(2, WORKER),
            ev(
                3,
                -60,
                ROOT,
                ActorKind::Agent,
                Known::AgentRole(AgentRole {
                    agent: ROOT.into(),
                    level: Some(Level::RootCoordinator),
                    lead: None,
                    domain: None,
                }),
            ),
        ]
    }

    /// A synthetic window: BLOCKED and ASK wake at once, calm and urgent kinds share one digest
    /// per window, a task-ended FYI and a 0 GB sweep never reach the root, and the logged rings
    /// are counted as they are.
    #[test]
    fn the_replay_counts_one_digest_per_window_and_direct_blocked_and_ask() {
        let mut events = base();
        events.extend([
            tell(10, 0, "READY", "ready"),
            tell(11, 1, "INFO", "calm"),
            tell(12, 2, "BLOCKED", "stuck"),
            tell(13, 3, "DONE", "done"),
            tell(14, 6, "ASK", "which?"),
            tell(15, 7, "INFO", "later"),
            tell(16, 8, "FYI", "task:p/1 ended by its record (Completed)"),
            ev(
                17,
                9,
                "host:h",
                ActorKind::Host,
                Known::MsgSent(MsgSent {
                    to: crate::event::COORDINATOR.into(),
                    kind: "INFO".into(),
                    reference: "sweep".into(),
                    text: "disk sweep (floor): freed 0.0 GB".into(),
                    closes: Vec::new(),
                    group: None,
                    answer_by: None,
                }),
            ),
            ev(
                18,
                2,
                "host:h",
                ActorKind::Host,
                Known::MsgDelivered(MsgDelivered {
                    to: ROOT.into(),
                    observed: AgentState::Idle,
                    rung: Some(at(2)),
                    attempts: Some(1),
                    ack: true,
                    session: None,
                    taken: false,
                }),
            ),
        ]);
        let w = count(&events, at(0), at(20), Duration::minutes(5));
        assert_eq!(w.logged_rings, 1);
        assert_eq!(w.logged_tells, 8);
        assert_eq!(w.outcomes.get(&Outcome::Direct), Some(&2), "{w:?}");
        assert_eq!(w.outcomes.get(&Outcome::Dropped), Some(&2), "{w:?}");
        assert_eq!(w.outcomes.get(&Outcome::Digested), Some(&4), "{w:?}");
        // READY, INFO, DONE flush at minute 5; INFO at 7 waits a window from its own send, to 12.
        assert_eq!(w.digest_wakes, 2, "{w:?}");
        assert_eq!(w.wakes, 4);
        assert_eq!(w.held_at_end, 0);
        let short = count(&events, at(0), at(8), Duration::minutes(5));
        assert_eq!(
            short.held_at_end, 1,
            "the INFO of minute 7 is still held at 8"
        );
    }

    /// #2951: the count asks the delivery's rule of the state as it was at the tell.
    #[test]
    fn the_result_of_a_chats_work_counts_as_direct_until_it_is_reported() {
        let sent = |n, min, by: &str, to: &str, kind: &str, reference: &str| {
            let mut e = tell(n, min, kind, "t");
            e.actor.id = by.into();
            if let Body::Known(Known::MsgSent(m)) = &mut e.body {
                (m.to, m.reference) = (to.into(), reference.into());
            }
            e
        };
        let root = crate::event::COORDINATOR;
        let mut events = base();
        events.extend([
            sent(10, -9, "agent:h/chat/1a2b", root, "TASK", "chat:1a2b"),
            sent(11, -8, ROOT, WORKER, "GO", "e010"),
            sent(12, 1, WORKER, root, "DONE", "e010"),
            sent(13, 2, ROOT, crate::event::BOARD_ACTOR, "DONE", "e010"),
            sent(14, 3, WORKER, root, "DONE", "e010"),
        ]);
        let w = count(&events, at(0), at(20), Duration::minutes(5));
        assert_eq!(w.outcomes.get(&Outcome::Direct), Some(&1), "{w:?}");
        assert_eq!(w.outcomes.get(&Outcome::Digested), Some(&1), "{w:?}");
    }

    /// Tells that reach some other agent, and the host's own old digests, are not root tells.
    #[test]
    fn tells_to_others_and_old_digests_are_not_counted() {
        let mut events = base();
        let mut other = tell(10, 0, "READY", "ready");
        if let Body::Known(Known::MsgSent(m)) = &mut other.body {
            m.to = WORKER.into();
        }
        let mut old = tell(11, 1, TELL_DIGEST, "2 relayed tells:");
        old.actor = Actor {
            kind: ActorKind::Host,
            id: "host:h".into(),
        };
        events.extend([other, old]);
        let w = count(&events, at(0), at(20), Duration::minutes(5));
        assert_eq!(w, Wakes::default());
    }
}
