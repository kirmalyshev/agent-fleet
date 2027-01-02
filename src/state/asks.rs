//! Asks: an ask's state and its transition table, its wire maps, and the lead-level inbox.

use super::*;
use crate::event::PrPhase;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Ask {
    #[serde(default)]
    pub project: String,
    pub task: Option<String>,
    pub by: String,
    pub question: String,
    pub options: Vec<String>,
    pub recommendation: Option<String>,
    pub context: Option<String>,
    /// A host's escalation (#567): `<cause>@<host>`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cause: Option<String>,
    /// `ask.raised`'s `note_options` (#1239).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub note_options: Vec<String>,
    /// `ask.raised`'s `not_urgent` (#1239).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub not_urgent: bool,
    /// `ask.raised`'s `lead` (#1252).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lead: Option<String>,
    /// `ask.raised`'s `reference` (#1252).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reference: Option<String>,
    /// `ask.raised`'s `rule` (#1741).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rule: Option<String>,
    /// `ask.raised`'s `why` (#1741).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub why: Option<String>,
    /// `ask.raised`'s `addressee` (#1750); `None`: the operator.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub addressee: Option<String>,
    /// `ask.raised`'s `passes` (#1750).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub passes: Vec<String>,
    /// `ask.raised`'s `merge_yes` (#2898).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub merge_yes: Option<crate::event::MergeYes>,
    /// `ask.raised`'s `builds` (#3172).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub builds: Option<crate::event::Builds>,
    /// How far the reminders of the one it waits on are (#1750, #2823).
    #[serde(flatten, default, with = "reminder_wire")]
    #[schemars(with = "reminder_wire::Wire")]
    pub reminder: Reminder,
    pub since: DateTime<Utc>,
}

/// What the hub's refusal of a withdrawal without words says of a card whose answer is in its
/// Undo time; a host reads it as "later".
pub const BEING_ANSWERED: &str = "is being answered: retry in a few seconds";

/// The host's `--waiting-min` when not set, in minutes: the term of a reminder. The hub, which
/// does not know a host's flag, reads it too.
pub const WAITING_MIN: u64 = 10;

/// The reminders of a question: the one it waits on once, then the project lead where one is
/// named above that one (#2823), then the root coordinator once.
/// `tell` carries the question as it was last put: its fate (`MailState`) says when the term
/// begins.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "at_step", rename_all = "snake_case")]
pub enum Reminder {
    Asked {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tell: Option<String>,
    },
    Reminded {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tell: Option<String>,
        /// `None`: read from the flags of an older binary, which kept no time.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        at: Option<DateTime<Utc>>,
    },
    /// The project lead was rung too.
    Raised { tell: String, at: DateTime<Utc> },
    /// The root coordinator was rung. `None` both: read from the flags of an older binary.
    Escalated {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tell: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        at: Option<DateTime<Utc>>,
    },
}

pub enum ReminderMove<'a> {
    /// The tell that first puts the question to its addressee.
    Carried { tell: &'a str },
    /// A host's `STILL-WAITING` about it; `middle`: to the project lead, not the coordinator.
    Rang {
        tell: &'a str,
        at: DateTime<Utc>,
        middle: bool,
    },
}

impl Default for Reminder {
    fn default() -> Self {
        Self::Asked { tell: None }
    }
}

impl Reminder {
    /// The transition table. `None`: refused.
    pub fn next(&self, e: &ReminderMove) -> Option<Reminder> {
        Some(match (self, e) {
            (Self::Asked { tell: None }, ReminderMove::Carried { tell }) => Self::Asked {
                tell: Some((*tell).into()),
            },
            (Self::Asked { .. }, ReminderMove::Rang { tell, at, .. }) => Self::Reminded {
                tell: Some((*tell).into()),
                at: Some(*at),
            },
            (
                Self::Reminded { .. },
                ReminderMove::Rang {
                    tell,
                    at,
                    middle: true,
                },
            ) => Self::Raised {
                tell: (*tell).into(),
                at: *at,
            },
            (
                Self::Reminded { .. } | Self::Raised { .. },
                ReminderMove::Rang {
                    tell,
                    at,
                    middle: false,
                },
            ) => Self::Escalated {
                tell: Some((*tell).into()),
                at: Some(*at),
            },
            _ => return None,
        })
    }
}

/// The wire of [`Reminder`]. An older binary reads and writes the two flags alone, so both are
/// written on for one release, and a state without `reminder` is what its flags mean.
mod reminder_wire {
    use super::Reminder;
    use serde::{Deserialize, Serialize};

    #[derive(Serialize, Deserialize, schemars::JsonSchema)]
    pub struct Wire {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reminder: Option<Reminder>,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        rung_lead: bool,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        rung_root: bool,
    }

    pub fn serialize<S: serde::Serializer>(r: &Reminder, s: S) -> Result<S::Ok, S::Error> {
        Wire {
            reminder: (*r != Reminder::default()).then(|| r.clone()),
            rung_lead: !matches!(r, Reminder::Asked { .. }),
            rung_root: matches!(r, Reminder::Escalated { .. }),
        }
        .serialize(s)
    }

    pub fn deserialize<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Reminder, D::Error> {
        let w = Wire::deserialize(d)?;
        Ok(match (w.reminder, w.rung_lead, w.rung_root) {
            (Some(r @ Reminder::Escalated { .. }), _, true) => r,
            (_, _, true) => Reminder::Escalated {
                tell: None,
                at: None,
            },
            // An older binary rang after this one wrote: its flag is further along.
            (None | Some(Reminder::Asked { .. }), true, _) => Reminder::Reminded {
                tell: None,
                at: None,
            },
            (r, _, _) => r.unwrap_or_default(),
        })
    }
}

/// An answered ask, and how far the answer got.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Answered {
    pub ask: Ask,
    pub answer: String,
    pub approve: bool,
    /// For an approval: the exact question text it applies to.
    pub approves: Option<String>,
    /// The `msg.sent` that carries the answer to the asker.
    pub msg: String,
    pub at: DateTime<Utc>,
    /// When the host saw the asker take the message; `None` while it is only sent.
    pub acked: Option<DateTime<Utc>>,
    /// The hold it was sent from (#1269); `None` for an answer sent at once.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hold: Option<AnswerHold>,
    /// `ask.answered`'s `avoidable` (#1741); `None`: not asked.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub avoidable: Option<bool>,
    /// The agent that answered (#1750); `None`: the operator.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub by: Option<String>,
    /// `ask.answered`'s `rule` and `why` (#2823).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rule: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub why: Option<String>,
    /// The `ask.answered` this is, by which a `decision.claimed` names it (#2823); `None`: kept
    /// before that was recorded.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub event: Option<String>,
    /// When the person first said that the decision was theirs to make (#2823).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub claimed_at: Option<DateTime<Utc>>,
    /// What the person said it should be, with that claim.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub claimed_words: Option<String>,
    /// Who was told of that claim.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub claimed_to: Vec<String>,
}

/// A question for a lead that one card to the operator passes on (#1750).
#[derive(Debug, Clone, PartialEq)]
pub struct Passed {
    pub ask: Ask,
    /// The card's `ask.raised` id.
    pub card: String,
}

/// The identity of a held answer (#1269).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct AnswerHold {
    /// The `answer.held` id: what an Undo names.
    pub held: String,
    /// The page's id of the press.
    pub press: String,
    /// When the hub sends it, by the hub's clock.
    pub until: DateTime<Utc>,
}

/// An answer the operator pressed that the hub has not sent yet (#1269).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Pending {
    pub ask: Ask,
    #[serde(flatten)]
    pub hold: AnswerHold,
    pub answer: String,
    pub approve: bool,
    /// The answer the card held at the press, on a change.
    pub replaces: Option<String>,
    /// The actor that pressed.
    pub by: String,
    pub at: DateTime<Utc>,
    /// The answer in force until this one is sent: an Undo goes back to it.
    pub prior: Option<Box<Answered>>,
    /// `answer.held`'s `avoidable` (#1741).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub avoidable: Option<bool>,
}

/// An ask withdrawn unanswered (`ask.withdrawn`): it decided nothing, so it is kept for the
/// record alone — who wrote it and why.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Withdrawn {
    pub ask: Ask,
    pub reason: String,
    /// `ask.withdrawn`'s `answer`: what the operator said in chat (#1741).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub answer: Option<String>,
    /// The actor that wrote the `ask.withdrawn`.
    pub by: String,
    pub at: DateTime<Utc>,
}

/// An `ask.raised` and how far it got, as one state. The wire writes them as the
/// `asks`/`answers`/`withdrawn` maps it always had, and a pending one also in `pending`.
#[derive(Debug, Clone, PartialEq)]
pub enum AskState {
    /// Not answered: on the board, or, with an `addressee`, waiting on that agent.
    Open(Ask),
    /// Passed on to the operator in another card (#1750): it waits on that card.
    Passed(Passed),
    /// The operator pressed an answer; it is saved, the asker is not told yet, and an Undo takes
    /// it back until its deadline.
    Pending(Pending),
    /// The operator answered; `acked` flips when the asker's host saw it take the tell.
    Answered(Answered),
    /// Withdrawn unanswered: the record alone.
    Withdrawn(Withdrawn),
}

/// What may move an ask: the `answer.held`/`answer.undone`/`ask.answered`/`ask.withdrawn`
/// bodies, a card that passes it on or is withdrawn, or a `msg.delivered` of the answer's own
/// tell (`msg` is its event id). Who may write a move is [`State::may_answer`]'s, not the table's.
pub enum AskMove<'a> {
    Held {
        /// The `answer.held` event's id.
        held: &'a str,
        d: &'a crate::event::AnswerHeld,
        by: &'a str,
        at: DateTime<Utc>,
    },
    Undone {
        held: &'a str,
        at: DateTime<Utc>,
    },
    Answered {
        d: &'a crate::event::AskAnswered,
        /// The agent that wrote it; `None`: a person.
        agent: Option<&'a str>,
        at: DateTime<Utc>,
    },
    Withdrawn {
        reason: &'a str,
        answer: Option<&'a str>,
        by: &'a str,
        at: DateTime<Utc>,
    },
    /// The card `card` passes this question on.
    Passed {
        card: &'a str,
    },
    /// The card `card` was withdrawn.
    Returned {
        card: &'a str,
    },
    Delivered {
        msg: &'a str,
        at: DateTime<Utc>,
    },
}

impl Ask {
    /// A host's card with no stall behind it: its offer to have a repository's cleanup written
    /// (#1891), cause `cleanup:<reason>:<owner/repo>@<host>`, or its worktrees nobody owns
    /// (#1830), cause `ownerless@<host>`, the agents its return after a crash did not bring
    /// back with nobody up to hear it (#2215), cause `comeback:<when>@<host>`, no coordinator
    /// (#3163), cause `comeback:coordinator@<host>`, a held input box
    /// (#2566), cause `box:<agent>@<host>`, or a `since` line it cannot read (#2968), cause
    /// `since@<host>`. The slow pass neither withdraws it nor rings it as an escalation, and it
    /// blocks no work. Only the host that raised it knows whether it still stands.
    pub fn no_stall(&self) -> bool {
        self.cause.as_deref().is_some_and(|c| {
            ["cleanup:", "ownerless@", "comeback:", "box:", "since@"]
                .iter()
                .any(|kind| c.starts_with(kind))
        })
    }
}

impl Ask {
    /// The one card about the worktrees from before the fleet (#2968), cause
    /// `ownerless@<host>/before-fleet`.
    pub(crate) fn about_old_trees(&self) -> bool {
        let ours = |c: &str| c.starts_with("ownerless@") && c.ends_with("/before-fleet");
        self.cause.as_deref().is_some_and(ours)
    }
}

impl AskState {
    /// The transition table; `None`: refused — a withdrawn ask moves no more. An answered one
    /// takes a new answer (it replaces the old and waits for its own tell's ack) or the one
    /// `msg.delivered` of its own tell that flips the ack. A pending answer (#1269) is taken back
    /// only by its own id and before its deadline, is sent as it was pressed, and refuses another
    /// press: the first one wins. An agent answers only an open question that is for an agent;
    /// a passed one waits for the operator, or goes back when its card is withdrawn (#1750).
    pub fn next(&self, e: &AskMove) -> Option<AskState> {
        let pend = |ask: &Ask, prior: Option<&Answered>, e: &AskMove| match e {
            AskMove::Held { held, d, by, at } => Some(AskState::Pending(Pending {
                ask: ask.clone(),
                hold: AnswerHold {
                    held: (*held).into(),
                    press: d.press.clone(),
                    until: d.until,
                },
                answer: d.answer.clone(),
                approve: d.approve,
                replaces: d.replaces.clone(),
                by: (*by).into(),
                at: *at,
                prior: prior.cloned().map(Box::new),
                avoidable: d.avoidable,
            })),
            _ => None,
        };
        match (self, e) {
            (AskState::Open(ask), AskMove::Held { .. }) => pend(ask, None, e),
            // A change names the answer it replaces, so a stale card changes nothing.
            (AskState::Answered(a), AskMove::Held { d, .. })
                if d.replaces.as_ref() == Some(&a.answer) =>
            {
                pend(&a.ask, Some(a), e)
            }
            (AskState::Pending(p), AskMove::Undone { held, at })
                if p.hold.held == *held && *at < p.hold.until =>
            {
                Some(match &p.prior {
                    Some(a) => AskState::Answered((**a).clone()),
                    None => AskState::Open(p.ask.clone()),
                })
            }
            (AskState::Open(ask), AskMove::Passed { card }) if ask.addressee.is_some() => {
                Some(AskState::Passed(Passed {
                    ask: ask.clone(),
                    card: (*card).into(),
                }))
            }
            (AskState::Passed(p), AskMove::Returned { card }) if p.card == *card => {
                Some(AskState::Open(p.ask.clone()))
            }
            (
                AskState::Open(ask),
                AskMove::Answered {
                    d,
                    agent: Some(agent),
                    at,
                },
            ) if ask.addressee.is_some() && !d.approve => Some(AskState::Answered(Answered {
                ask: ask.clone(),
                answer: d.answer.clone(),
                approve: false,
                approves: None,
                msg: d.msg.clone(),
                at: *at,
                acked: None,
                hold: None,
                avoidable: None,
                by: Some((*agent).into()),
                rule: d.rule.clone(),
                why: d.why.clone(),
                event: None,
                claimed_at: None,
                claimed_words: None,
                claimed_to: Vec::new(),
            })),
            (_, AskMove::Answered { agent: Some(_), .. }) => None,
            (AskState::Pending(p), AskMove::Answered { d, at, .. })
                if d.answer == p.answer && d.approve == p.approve =>
            {
                Some(AskState::Answered(Answered {
                    ask: p.ask.clone(),
                    answer: d.answer.clone(),
                    approve: d.approve,
                    approves: d.approves.clone(),
                    msg: d.msg.clone(),
                    at: *at,
                    acked: None,
                    hold: Some(p.hold.clone()),
                    avoidable: d.avoidable,
                    by: None,
                    rule: d.rule.clone(),
                    why: d.why.clone(),
                    event: None,
                    claimed_at: None,
                    claimed_words: None,
                    claimed_to: Vec::new(),
                }))
            }
            // The tell of the answer in force may still be acked meanwhile.
            (AskState::Pending(p), AskMove::Delivered { msg, at }) => {
                let prior = AskState::Answered(p.prior.as_deref()?.clone());
                let AskState::Answered(a) = prior.next(&AskMove::Delivered { msg, at: *at })?
                else {
                    return None;
                };
                Some(AskState::Pending(Pending {
                    prior: Some(Box::new(a)),
                    ..p.clone()
                }))
            }
            (
                AskState::Open(ask)
                | AskState::Passed(Passed { ask, .. })
                | AskState::Answered(Answered { ask, .. }),
                AskMove::Answered { d, at, .. },
            ) => Some(AskState::Answered(Answered {
                ask: ask.clone(),
                answer: d.answer.clone(),
                approve: d.approve,
                approves: d.approves.clone(),
                msg: d.msg.clone(),
                at: *at,
                acked: None,
                hold: None,
                avoidable: d.avoidable,
                by: None,
                rule: d.rule.clone(),
                why: d.why.clone(),
                event: None,
                claimed_at: None,
                claimed_words: None,
                claimed_to: Vec::new(),
            })),
            (
                // Pending without words too: the hub refuses to write one ([`BEING_ANSWERED`]), but a
                // log that has it already must fold as it always did.
                AskState::Open(ask)
                | AskState::Passed(Passed { ask, .. })
                | AskState::Pending(Pending { ask, .. }),
                AskMove::Withdrawn {
                    reason,
                    answer,
                    by,
                    at,
                },
            ) => Some(AskState::Withdrawn(Withdrawn {
                ask: ask.clone(),
                reason: (*reason).into(),
                answer: answer.map(Into::into),
                by: (*by).into(),
                at: *at,
            })),
            (AskState::Answered(a), AskMove::Delivered { msg, at })
                if a.msg == *msg && a.acked.is_none() =>
            {
                let mut a = a.clone();
                a.acked = Some(*at);
                Some(AskState::Answered(a))
            }
            _ => None,
        }
    }

    /// The ask itself, however far it got.
    pub fn ask(&self) -> &Ask {
        match self {
            AskState::Open(a) => a,
            AskState::Passed(p) => &p.ask,
            AskState::Pending(p) => &p.ask,
            AskState::Answered(a) => &a.ask,
            AskState::Withdrawn(w) => &w.ask,
        }
    }

    /// While the asker still waits for an answer: open, passed on, or a first answer is pending
    /// (the asker is told only when it is sent).
    pub fn open(&self) -> Option<&Ask> {
        match self {
            AskState::Open(a) => Some(a),
            AskState::Passed(p) => Some(&p.ask),
            AskState::Pending(p) if p.prior.is_none() => Some(&p.ask),
            _ => None,
        }
    }

    /// The answer waiting for its deadline, if there is one.
    pub fn pending(&self) -> Option<&Pending> {
        match self {
            AskState::Pending(p) => Some(p),
            _ => None,
        }
    }

    /// The answer record, once there is one.
    #[cfg(test)]
    pub fn answered(&self) -> Option<&Answered> {
        match self {
            AskState::Answered(a) => Some(a),
            _ => None,
        }
    }

    /// The withdrawal record, once there is one.
    #[cfg(test)]
    pub fn withdrawal(&self) -> Option<&Withdrawn> {
        match self {
            AskState::Withdrawn(w) => Some(w),
            _ => None,
        }
    }
}

// `State.asks` on the wire: the three maps it always was, so an older peer and a rollback
// read them; one enum inside. A pending ask stays in the map it was in, for older readers, and
// is also in `pending`, which wins here. `//`, not `///`: flattened, a doc comment here would describe
// the whole `/state`.
#[derive(Default, Serialize, Deserialize, JsonSchema)]
pub struct AskWire {
    /// Open asks by the id of their `ask.raised`.
    pub asks: BTreeMap<String, Ask>,
    /// Asks answered on the board; kept for 24 h after the ack.
    #[serde(default)]
    pub answers: BTreeMap<String, Answered>,
    /// Asks withdrawn; kept for 24 h.
    #[serde(default)]
    pub withdrawn: BTreeMap<String, Withdrawn>,
    /// Asks with an answer pressed and not sent yet (#1269).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub pending: BTreeMap<String, Pending>,
    /// The card of each open ask passed on to the operator (#1750); it is in `asks` too.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub passed: BTreeMap<String, String>,
}

pub mod ask_wire {
    use super::*;
    use serde::{Deserializer, Serializer};

    pub fn serialize<S: Serializer>(
        asks: &BTreeMap<String, AskState>,
        s: S,
    ) -> Result<S::Ok, S::Error> {
        let mut w = AskWire::default();
        for (id, a) in asks {
            match a {
                AskState::Open(ask) => {
                    w.asks.insert(id.clone(), ask.clone());
                }
                AskState::Passed(p) => {
                    w.asks.insert(id.clone(), p.ask.clone());
                    w.passed.insert(id.clone(), p.card.clone());
                }
                AskState::Pending(p) => {
                    match &p.prior {
                        Some(a) => drop(w.answers.insert(id.clone(), (**a).clone())),
                        None => drop(w.asks.insert(id.clone(), p.ask.clone())),
                    }
                    w.pending.insert(id.clone(), p.clone());
                }
                AskState::Answered(a) => {
                    w.answers.insert(id.clone(), a.clone());
                }
                AskState::Withdrawn(x) => {
                    w.withdrawn.insert(id.clone(), x.clone());
                }
            }
        }
        w.serialize(s)
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(
        d: D,
    ) -> Result<BTreeMap<String, AskState>, D::Error> {
        let w = AskWire::deserialize(d)?;
        let mut out = BTreeMap::new();
        out.extend(w.asks.into_iter().map(|(id, a)| (id, AskState::Open(a))));
        out.extend(
            w.answers
                .into_iter()
                .map(|(id, a)| (id, AskState::Answered(a))),
        );
        out.extend(
            w.withdrawn
                .into_iter()
                .map(|(id, x)| (id, AskState::Withdrawn(x))),
        );
        out.extend(
            w.pending
                .into_iter()
                .map(|(id, p)| (id, AskState::Pending(p))),
        );
        for (id, card) in w.passed {
            if let Some(AskState::Open(ask)) = out.get(&id) {
                let ask = ask.clone();
                out.insert(id, AskState::Passed(Passed { ask, card }));
            }
        }
        Ok(out)
    }
}

/// How long a merge card's answer stays where the state knows nothing of its pull request: a card
/// answered before the READY that opens its lifecycle must not be forgotten in between.
const UNKNOWN_PR_KEPT: chrono::Duration = chrono::Duration::days(30);

impl State {
    /// The closed asks whose time in the state is up at `now`. On a merge card a word that holds
    /// stays past its own time while a yes to the same pull request, not newer than it, stands
    /// (#2898): without the word that yes would count again. A yes is kept by no other card, so
    /// no two keep each other.
    pub(super) fn asks_to_forget(&self, now: DateTime<Utc>) -> Vec<String> {
        let is_over = |a: &AskState| {
            let (ask, since) = match a {
                AskState::Answered(a) => (&a.ask, a.acked.unwrap_or(a.at)),
                AskState::Withdrawn(w) if w.answer.is_some() => (&w.ask, w.at),
                AskState::Withdrawn(w) => return now - w.at > ANSWER_KEPT,
                AskState::Open(_) | AskState::Passed(_) | AskState::Pending(_) => return false,
            };
            // The age first: this runs on every event.
            let age = now - since;
            age > ANSWER_KEPT && (self.answer_kept_for(ask)).is_some_and(|kept| age > kept)
        };
        let mut over: Vec<(&String, &AskState)> =
            self.asks.iter().filter(|(_, a)| is_over(a)).collect();
        if over
            .iter()
            .any(|(_, a)| !self.merge_prs(a.ask()).is_empty())
        {
            let yeses: Vec<(DateTime<Utc>, Vec<String>)> = (self.asks.iter())
                .filter(|(id, _)| !over.iter().any(|(gone, _)| gone == id))
                .filter_map(|(_, a)| Some((a.merge_yes_at()?, self.merge_prs(a.ask()))))
                .collect();
            over.retain(|(_, a)| {
                let prs = self.merge_prs(a.ask());
                !a.merge_word().is_some_and(|(at, word)| {
                    word != MergeWord::Yes
                        && (yeses.iter())
                            .any(|(yes, of)| *yes <= at && of.iter().any(|pr| prs.contains(pr)))
                })
            });
        }
        over.into_iter().map(|(id, _)| id.clone()).collect()
    }

    /// How long the answer of `ask` stays once read; `None`: as long as its pull request has not
    /// ended. Longer than `ANSWER_KEPT` for a merge card, so that a no is not forgotten
    /// (#2823), and for the one card about the worktrees from before the fleet.
    pub(super) fn answer_kept_for(&self, ask: &Ask) -> Option<chrono::Duration> {
        if ask.about_old_trees() {
            return Some(ONE_CARD_KEPT);
        }
        if !is_merge_approval(ask.rule.as_deref()) {
            return Some(ANSWER_KEPT);
        }
        let marked = ask.merge_yes.iter().flat_map(|m| &m.merges);
        let mut prs: Vec<(&str, u64)> = marked.map(|m| (m.repo.as_str(), m.pr)).collect();
        prs.extend(ask.reference.as_deref().and_then(|r| self.referred_pr(r)));
        // As long as the one that needs it longest: one card may ask for several merges.
        prs.into_iter()
            .map(|(repo, pr)| self.pr_kept_for(repo, pr))
            .try_fold(ANSWER_KEPT, |longest, kept| Some(longest.max(kept?)))
    }

    /// [`Self::answer_kept_for`] of one pull request a merge card asks for.
    fn pr_kept_for(&self, repo: &str, pr: u64) -> Option<chrono::Duration> {
        let key = Self::verdict_key(repo, pr);
        if let Some(lifecycle) = self.prs.get(&key) {
            return match lifecycle {
                crate::pr_lifecycle::PrLifecycle::Open(_) => None,
                crate::pr_lifecycle::PrLifecycle::Ended(_) => Some(ANSWER_KEPT),
            };
        }
        match self.pr_states.get(&key) {
            Some(seen) => match seen.state.state {
                PrPhase::Merged | PrPhase::Closed => Some(ANSWER_KEPT),
                PrPhase::Open | PrPhase::Draft => None,
            },
            None => Some(UNKNOWN_PR_KEPT),
        }
    }
}

/// How long an acked answer stays in the state, measured against later events' `ts`; that of a
/// merge card stays longer ([`State::answer_kept_for`]).
pub const ANSWER_KEPT: chrono::Duration = chrono::Duration::hours(24);

/// The same for the card about the worktrees from before the fleet (#2968): it comes once, its
/// host may be off for days, and only its answer in the state lets anything go.
pub const ONE_CARD_KEPT: chrono::Duration = chrono::Duration::days(30);

/// The hub's Undo time (#1269): how long an answer is held before it is sent. The page keeps an
/// answered card at least this long, so there is one clock (#1350).
pub const UNDO_TIME: chrono::Duration = chrono::Duration::seconds(5);

/// How long `/board` still sends a card after its Undo time and its taking (#3114). The Inbox hides
/// it sooner (`isOver`, `web/src/inbox.ts`), and that stays the visible rule, so this time must stay
/// longer. A card still on screen can leave at this time all the same: a Change opened with nothing
/// typed, and the answered cards a goal's page shows, which have no time limit of their own.
pub const LONG_OVER: chrono::Duration = chrono::Duration::minutes(10);

/// What "Send it back: the lead decides" answers (#2881); `web/src/inbox.ts` writes the same.
pub(crate) const SENT_BACK: &str = "Decide this yourself";

/// How the answer of a question passed on begins when its card is sent back: "Sent back: <name>
/// decides". `web/src/inbox.ts` reads the same.
pub(crate) const SENT_BACK_FOR: &str = "Sent back: ";

/// One Inbox row: a question from a lead or the root coordinator, open or answered.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct InboxItem {
    /// The `ask.raised` id.
    pub id: String,
    pub level: Level,
    pub ask: Ask,
    pub answer: Option<Answered>,
    /// Who has the answer now (#1350): the asker, or the lead or root it was handed on to.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub holder: Option<String>,
    /// The answer pressed and not sent yet (#1269); `answer` is then the one it would replace.
    #[serde(default)]
    pub pending: Option<PendingAnswer>,
    /// Whether answering it unblocks work (#1239): a host's escalation, or an ask on a task that
    /// another open task waits on. Such cards come first.
    #[serde(default)]
    pub blocks: bool,
    /// Who runs the work the question is about, now (#1252): `None` when the ask names no lead
    /// and no work (the board then names no lead).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lead: Option<InboxLead>,
    /// Set on a question whose asker is down with nobody in its place (#1415): the card moves to
    /// a section of its own unless it blocks work.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gone: Option<AskerGone>,
    /// Set where the board may offer to send the card back (#2881), to who then decides: an
    /// implementer's lead, else who gets the answer. An agent asked, by a rule a chat may answer
    /// too (`decide::chat_may_close`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub send_back: Option<String>,
}

impl InboxItem {
    /// "Long over" (#3114): answered, taken by an agent, nothing pending, and [`LONG_OVER`] past
    /// the later of that taking and the end of the Undo time, by the hub's clock. `/board` leaves
    /// such a card out; the state keeps it. An open card never is.
    pub fn is_long_over(&self, now: DateTime<Utc>) -> bool {
        let Some(a) = self.answer.as_ref().filter(|_| self.pending.is_none()) else {
            return false;
        };
        let Some(taken) = a.acked else {
            return false;
        };
        // The one card about the old worktrees (#2968), answered in own words: it can still be
        // changed to its option.
        if self.ask.about_old_trees() && !self.ask.options.contains(&a.answer) {
            return false;
        }
        let undo_ends = a.hold.as_ref().map_or(a.at + UNDO_TIME, |h| h.until);
        now - taken.max(undo_ends) >= LONG_OVER
    }
}

/// A question that outlived its asker (#1415).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct AskerGone {
    /// Who the hub hands the answer on to (`State::next_up`); `None` while no lead of the asker
    /// and no coordinator is up.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub to: Option<String>,
    /// The ask's task is finished or cancelled.
    #[serde(default)]
    pub finished: bool,
}

/// The lead of an Inbox card's work (#1252), after renames and handoffs.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct InboxLead {
    /// The agent id running the work now.
    pub agent: String,
    /// The title of the task `reference` names.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// The link to its issue or PR.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reference: Option<String>,
}

/// A pending answer as the board reads it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct PendingAnswer {
    pub answer: String,
    pub approve: bool,
    pub held: String,
    pub until: DateTime<Utc>,
    pub by: String,
    pub at: DateTime<Utc>,
    /// The held tick (#1741).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub avoidable: Option<bool>,
}

impl From<&Pending> for PendingAnswer {
    fn from(p: &Pending) -> Self {
        Self {
            answer: p.answer.clone(),
            approve: p.approve,
            held: p.hold.held.clone(),
            until: p.hold.until,
            by: p.by.clone(),
            at: p.at,
            avoidable: p.avoidable,
        }
    }
}

impl State {
    /// Whether `writer` may write the `ask.withdrawn` for `ask`: it is the asker, sits on the
    /// asker's lead chain, or holds the root-coordinator role; a host's escalation, any host or
    /// the root coordinator, and one about a PR's review rounds also a lead of that work (#1326).
    /// The hub refuses anyone else.
    pub fn may_withdraw(&self, writer: &str, ask: &Ask) -> bool {
        let root = self
            .roles
            .get(writer)
            .is_some_and(|r| r.level == Level::RootCoordinator);
        // A host's escalation is the root's host's to withdraw, and the root may have moved.
        if ask.by.starts_with("host:") {
            return root || writer.starts_with("host:") || self.leads_review(writer, ask);
        }
        writer == ask.by || self.chain(&ask.by).contains(&writer) || root
    }

    /// What became of an ask that is no longer open, and in which words, for a chat to tell the
    /// person (#2192); `None` while it is open.
    pub fn closed_how(&self, id: &str) -> Option<String> {
        Some(match self.asks.get(id)? {
            AskState::Answered(a) => format!("is already answered on the board: {}", a.answer),
            AskState::Pending(p) => format!("is being answered on the board: {}", p.answer),
            AskState::Withdrawn(w) => match &w.answer {
                Some(answer) => format!("is already answered in chat by {}: {answer}", w.by),
                None => format!("is already withdrawn: {}", w.reason),
            },
            AskState::Open(_) | AskState::Passed(_) => return None,
        })
    }

    /// Whether `writer` writes as a chat does (#2192): its id says so and no agent of it is up.
    pub fn writes_as_chat(&self, writer: &str) -> bool {
        writer.split('/').nth(1) == Some("chat") && !self.agents.contains_key(writer)
    }

    /// Whether `writer` is a chat that handed a task in (#2192), and no agent that is up.
    pub fn is_chat(&self, writer: &str) -> bool {
        !self.agents.contains_key(writer)
            && self
                .given_work
                .values()
                .any(|w| w.chat.as_deref() == Some(writer))
    }

    /// Why the chat `writer` may not close the ask `id` with the person's words (#2192); `None`:
    /// it may. A list of what is allowed, field by field: whatever it does not name waits for a
    /// press. It reads fields only: what a question's text asks for is not seen.
    pub fn refuses_chat_answer(
        &self,
        writer: &str,
        id: &str,
        answer: Option<&str>,
    ) -> Option<&'static str> {
        let Some(AskState::Open(card)) = self.asks.get(id) else {
            return Some("it is not an open card");
        };
        let passed: Vec<&Ask> = self
            .asks
            .values()
            .filter_map(|a| match a {
                AskState::Passed(p) if p.card == id => Some(&p.ask),
                _ => None,
            })
            .collect();
        let of_task = |ask: &Ask| {
            self.given_work
                .values()
                .filter(|w| w.chat.as_deref() == Some(writer))
                .any(|w| {
                    w.agents.iter().filter(|(_, l)| !l.ended).any(|(who, l)| {
                        self.current(who) == self.current(&ask.by)
                            || ask.task.as_ref().is_some_and(|t| l.tasks.contains(t))
                    })
                })
        };
        let has_command = |ask: &Ask| {
            let lines = ask.context.iter().flat_map(|c| c.lines());
            lines.into_iter().any(|l| parse_command_line(l).is_some())
        };
        let rule = card.rule.as_deref().map(str::trim).unwrap_or_default();
        let allowed = crate::decide::chat_may_close;
        // A question passed on needs no rule; one it does name is read as the card's is.
        let bad_rule = |ask: &Ask| {
            let rule = ask.rule.as_deref().map(str::trim).unwrap_or_default();
            !rule.is_empty() && !allowed(rule)
        };
        let of_a_pr = |ask: &Ask| {
            let reference = ask.reference.as_deref();
            reference.is_some_and(|r| self.prs.contains_key(&r.to_ascii_lowercase()))
        };
        if answer.is_none_or(|a| a.trim().is_empty()) {
            Some("a chat closes a question only with the person's words")
        } else if !of_task(card) && !passed.iter().any(|a| of_task(a)) {
            Some("it is not a question of a task this chat handed in")
        } else if self.answerer(card).is_some() {
            Some("it waits on an agent, not on the person")
        } else if card.by.starts_with("host:") || card.cause.is_some() {
            Some("it comes from a host")
        } else if has_command(card) || passed.iter().any(|a| has_command(a)) {
            Some("it has a command to run")
        } else if !card.note_options.is_empty() {
            Some("it has a choice that needs a note on the board")
        } else if of_a_pr(card) || passed.iter().any(|a| of_a_pr(a)) {
            Some("it is about a pull request")
        } else if !allowed(rule) || passed.iter().any(|a| bad_rule(a)) {
            Some("its rule is not one a chat may answer under")
        } else {
            None
        }
    }

    /// Whether the ask `id` waits for a press on the board (#2173): `writer` may not close it
    /// with a chat answer. Its own ask and a question that waits on an agent never do. Else it
    /// does when the card (for a question passed on, the card that carries it) has a command to
    /// run, comes from a host, or names no rule a chat may close (`decide::chat_may_close`).
    pub fn needs_press(&self, writer: &str, id: &str) -> bool {
        let open = |id: &str| match self.asks.get(id)? {
            AskState::Open(a)
            | AskState::Passed(Passed { ask: a, .. })
            | AskState::Pending(Pending { ask: a, .. }) => Some(a),
            _ => None,
        };
        // By who each is now: a renamed agent's own card stays its own.
        let Some(ask) = open(id).filter(|a| self.current(&a.by) != self.current(writer)) else {
            return false;
        };
        let card = match self.asks.get(id) {
            Some(AskState::Passed(p)) => open(&p.card).unwrap_or(ask),
            _ if self.answerer(ask).is_some() => return false,
            _ => ask,
        };
        let command = card
            .context
            .iter()
            .flat_map(|c| c.lines())
            .any(|l| parse_command_line(l).is_some());
        let rule = card.rule.as_deref().map(str::trim).unwrap_or_default();
        command || card.by.starts_with("host:") || !crate::decide::chat_may_close(rule)
    }

    /// Whether `writer` leads the work of the PR that `ask` calls too wide to converge. A host
    /// from before #1326 raises such an ask; a newer one tells the lead.
    fn leads_review(&self, writer: &str, ask: &Ask) -> bool {
        let Some(pr) = ask
            .cause
            .as_deref()
            .and_then(|c| c.strip_prefix("review-rounds:"))
            .and_then(|c| c.rsplit_once('@'))
            .map(|(pr, _)| pr)
        else {
            return false;
        };
        let Some((repo, n)) = pr.rsplit_once('#') else {
            return false;
        };
        let of_worker = n
            .parse()
            .ok()
            .and_then(|n| self.implementer_of(repo, n))
            .is_some_and(|who| self.chain(who).contains(&writer));
        of_worker || self.leads_domain(writer, repo)
    }

    /// Whom `ask` is for: its addressee. An agent with no declared role has no lead to go to, so
    /// its question is the root coordinator's while one is up (#2714). `None`: the operator's.
    pub(crate) fn asked_of<'a>(&self, ask: &'a Ask) -> Option<&'a str> {
        ask.addressee.as_deref().or_else(|| {
            let roleless = crate::event::is_agent_id(&ask.by)
                && !self.roles.contains_key(&ask.by)
                && !self.roles.contains_key(&self.running_now(&ask.by));
            (roleless
                && ask.cause.is_none()
                && ask.passes.is_empty()
                && self.coordinator().is_some())
            .then_some(COORDINATOR)
        })
    }

    /// Whether `writer`, an agent, may answer `ask` (#1750): the question is for an agent, and
    /// `writer` is that agent, after renames and handoffs, or the root coordinator. Never the
    /// asker, never an approval, and it does not matter who else is up.
    pub fn may_answer(&self, writer: &str, ask: &Ask) -> bool {
        let Some(to) = self.asked_of(ask) else {
            return false;
        };
        let asker = writer == ask.by || writer == self.running_now(&ask.by);
        let lead = self.recipient(to).map(|l| self.running_now(l));
        !asker
            && (lead.as_deref() == Some(writer)
                || self.project_lead(&ask.project).as_deref() == Some(writer)
                || self.coordinator() == Some(writer))
    }

    /// The agent named to lead `project` above the leads of its goals (`lead.project`, #2823),
    /// by the id it runs as now. `None`: nobody is named.
    pub fn project_lead(&self, project: &str) -> Option<String> {
        self.project_leads.get(project).map(|l| self.running_now(l))
    }

    /// Whom `ask` waits on now (#1750), computed and never stored: its addressee when it is up,
    /// else the project lead, else the root coordinator, else the operator (`None`), so no
    /// question is lost.
    pub fn answerer(&self, ask: &Ask) -> Option<String> {
        let to = self.recipient(self.asked_of(ask)?);
        let asker = self.running_now(&ask.by);
        to.map(|l| self.running_now(l))
            .into_iter()
            .chain(self.project_lead(&ask.project))
            .chain(self.coordinator().map(str::to_string))
            .find(|a| *a != asker && self.agents.contains_key(a))
    }

    /// Whom a question `me` raises is for (#1750): an implementer's goes to its lead, one with no
    /// lead to the coordinator. `None`: the operator, as for anyone else, and for an implementer
    /// whose lead is a person.
    pub fn addressee_of(&self, me: &str) -> Option<String> {
        if self.roles.get(me)?.level != Level::Implementer {
            return None;
        }
        match self.tree_lead(me) {
            Some(l) if l != COORDINATOR && !crate::event::is_agent_id(&l) => None,
            Some(l) => Some(l),
            None => Some(COORDINATOR.into()),
        }
    }

    /// The questions waiting on the agents under `prefix` (one host's session, `agent_prefix`) to
    /// ring again (#1750), as `(ask, whom, question)`: the one it waits on, then the project
    /// lead where one stands above that one, then the root coordinator, each after a term of
    /// `min` ([`State::term_over`]). It never becomes the operator's by this.
    pub fn asks_to_ring<'a>(
        &'a self,
        prefix: &str,
        now: DateTime<Utc>,
        min: chrono::Duration,
    ) -> Vec<(&'a String, String, &'a Ask)> {
        self.asks
            .iter()
            .filter_map(|(id, a)| match a {
                AskState::Open(a) if self.asked_of(a).is_some() => Some((id, a)),
                _ => None,
            })
            .filter_map(|(id, a)| {
                let waits_on = self.answerer(a)?;
                let above = self.middle_lead(a, &waits_on);
                // Whom to ring, after whose turns, the tell and the start of the term.
                let (to, turns_of, tell, from) = match &a.reminder {
                    Reminder::Asked { tell } => {
                        (waits_on.clone(), waits_on, tell.as_deref(), a.since)
                    }
                    Reminder::Reminded { tell, at } => {
                        let to = above.or_else(|| self.coordinator().map(str::to_string))?;
                        let from = at.unwrap_or(a.since + min);
                        (to, waits_on, tell.as_deref(), from)
                    }
                    Reminder::Raised { tell, at } => {
                        let root = self.coordinator()?.to_string();
                        let rung = self.project_lead(&a.project).unwrap_or(waits_on);
                        (root, rung, Some(tell.as_str()), *at)
                    }
                    Reminder::Escalated { .. } => return None,
                };
                // Nobody is rung twice over, and nobody about its own question.
                let again = !matches!(a.reminder, Reminder::Asked { .. })
                    && (to == turns_of || to == self.running_now(&a.by));
                let over = self.term_over(tell, from, &turns_of, now, min);
                (!again && over && to.starts_with(prefix)).then_some((id, to, a))
            })
            .collect()
    }

    /// Since when the root coordinator has had the question `ask` with no answer, once that is
    /// a whole term: one rung to it for the second time, or waiting on it and reminded. `None`
    /// also for an answered one, and where an older binary kept no time of the ring.
    #[allow(dead_code)] // the board reads it (#2823, part 14)
    pub fn coordinator_silent_since(&self, ask: &str, now: DateTime<Utc>) -> Option<DateTime<Utc>> {
        let AskState::Open(a) = self.asks.get(ask)? else {
            return None;
        };
        let root = self.coordinator()?;
        let (tell, at) = match &a.reminder {
            Reminder::Escalated { tell, at } => (tell, (*at)?),
            Reminder::Reminded { tell, at } if self.answerer(a).as_deref() == Some(root) => {
                (tell, (*at)?)
            }
            _ => return None,
        };
        let term = chrono::Duration::minutes(WAITING_MIN as i64);
        self.term_over(tell.as_deref(), at, root, now, term)
            .then(|| self.question_reached(tell.as_deref(), at).unwrap_or(at))
    }

    /// The project lead as a level of its own between `waits_on` and the coordinator. `None`
    /// where nobody is named, it is one of the two already, it is the asker, or it is not up.
    fn middle_lead(&self, a: &Ask, waits_on: &str) -> Option<String> {
        let lead = self.project_lead(&a.project)?;
        (lead != waits_on
            && self.coordinator() != Some(lead.as_str())
            && lead != self.running_now(&a.by)
            && self.agents.contains_key(&lead))
        .then_some(lead)
    }

    /// Whether the term of a reminder to `to` is over. It begins when the tell that carries the
    /// question was delivered, or at `from` where no tell is known, and begins again when a turn
    /// of `to` ends. Three terms after `from` it is over whatever the tell and the turn say.
    pub(super) fn term_over(
        &self,
        tell: Option<&str>,
        from: DateTime<Utc>,
        to: &str,
        now: DateTime<Utc>,
        min: chrono::Duration,
    ) -> bool {
        if now - from >= min * 3 {
            return true;
        }
        let Some(delivered) = self.question_reached(tell, from) else {
            return false;
        };
        match self.agents.get(to) {
            Some(a) if a.state == AgentState::Working => false,
            Some(a) => now - delivered.max(a.since) >= min,
            None => now - delivered >= min,
        }
    }

    /// When `tell` reached its reader; `None`: not yet. A tell the state no longer has, and one
    /// that was closed some other way, counts from `from`.
    fn question_reached(&self, tell: Option<&str>, from: DateTime<Utc>) -> Option<DateTime<Utc>> {
        let state = |id: &str| self.mail.get(id).map(Mail::state);
        let at = match tell.and_then(state) {
            Some(MailState::Digested { digest }) => state(digest),
            other => other,
        };
        match at {
            Some(MailState::Sent) => None,
            Some(MailState::Delivered { at, .. } | MailState::Read { at, .. }) => Some(*at),
            _ => Some(from),
        }
    }

    /// The open question that the tell `d` of `by` puts to its recipient: `agent-fleet ask` names
    /// it as the ref, `tell <x> ASK` only in the words of [`how_to_answer`]. One that `by` did not
    /// raise, or that is not for the recipient, is only talked about (#2967): a lead that asks the
    /// coordinator about its agent's ask names that one as the ref and its own in the words.
    pub(super) fn ask_carried<'a>(
        &self,
        by: &str,
        d: &'a crate::event::MsgSent,
    ) -> Option<&'a str> {
        if d.kind != "ASK" {
            return None;
        }
        let name = |id: &str| self.running_now(self.recipient(id).unwrap_or(id));
        let to = name(&d.to);
        let put = |id: &str| {
            matches!(self.asks.get(id), Some(AskState::Open(a))
                if name(&a.by) == name(by)
                    && (self.asked_of(a).is_some_and(|x| name(x) == to)
                        || self.answerer(a).as_ref() == Some(&to)
                        // `agent-fleet ask` goes to the coordinator when the addressee is not
                        // up, also past a project lead that waits on it then.
                        || self.coordinator() == Some(to.as_str())
                            && (self.asked_of(a))
                                .is_some_and(|x| !self.agents.contains_key(&name(x)))))
        };
        let quoted = (d.text.rsplit_once("[ask "))
            .and_then(|(_, tail)| tail.split_once(':'))
            .map(|(id, _)| id);
        [Some(d.reference.as_str()), quoted]
            .into_iter()
            .flatten()
            .find(|id| put(id))
    }

    /// A host rang `to` about `ask` by the tell `tell`.
    pub(super) fn ask_rang(&mut self, ask: &str, to: &str, tell: &str, at: DateTime<Utc>) {
        let middle = matches!(self.asks.get(ask), Some(AskState::Open(a))
            if self.project_lead(&a.project).as_deref() == Some(to)
                && self.coordinator() != Some(to));
        self.move_reminder(ask, &ReminderMove::Rang { tell, at, middle });
    }

    pub(super) fn move_reminder(&mut self, ask: &str, e: &ReminderMove) {
        if let Some(AskState::Open(a)) = self.asks.get_mut(ask)
            && let Some(next) = a.reminder.next(e)
        {
            a.reminder = next;
        }
    }

    /// The ask of `a`, while the operator is the one it waits on: not one for a lead that can
    /// take it, nor one another card passes on (#1750).
    pub fn operators_open<'a>(&self, a: &'a AskState) -> Option<&'a Ask> {
        if matches!(a, AskState::Passed(_)) {
            return None;
        }
        a.open().filter(|a| self.answerer(a).is_none())
    }

    /// The questions the board's Inbox shows: the operator's, open first, then the answered
    /// ones (an implementer's too, #1181; a host's escalation, #567). A question for an agent
    /// shows only while nobody but the operator can take it, and an agent's answer never
    /// (#1750).
    pub fn inbox(&self) -> Vec<InboxItem> {
        // A host's escalation rings the root: it shows at the root's level. An asker with no
        // role shows as the lowest.
        let level = |by: &str| {
            if by.starts_with("host:") {
                return Level::RootCoordinator;
            }
            self.roles.get(by).map_or(Level::Implementer, |r| r.level)
        };
        self.asks
            .iter()
            .filter_map(|(id, a)| match a {
                AskState::Passed(_) => None,
                AskState::Open(_) if self.operators_open(a).is_none() => None,
                AskState::Answered(x) if x.by.is_some() => None,
                AskState::Open(ask) => Some(InboxItem {
                    id: id.clone(),
                    level: level(&ask.by),
                    ask: ask.clone(),
                    answer: None,
                    holder: None,
                    pending: None,
                    blocks: self.ask_blocks(ask),
                    lead: self.ask_lead(ask),
                    gone: self.asker_gone(ask),
                    send_back: self.sent_back_to(ask),
                }),
                AskState::Pending(p) => Some(InboxItem {
                    id: id.clone(),
                    level: level(&p.ask.by),
                    ask: p.ask.clone(),
                    answer: p.prior.as_deref().cloned(),
                    holder: p.prior.as_deref().map(|a| self.holder(id, a)),
                    pending: Some(p.into()),
                    blocks: p.prior.is_none() && self.ask_blocks(&p.ask),
                    lead: self.ask_lead(&p.ask),
                    gone: p.prior.is_none().then(|| self.asker_gone(&p.ask)).flatten(),
                    send_back: self.sent_back_to(&p.ask),
                }),
                AskState::Answered(a) => Some(InboxItem {
                    id: id.clone(),
                    level: level(&a.ask.by),
                    ask: a.ask.clone(),
                    answer: Some(a.clone()),
                    holder: Some(self.holder(id, a)),
                    pending: None,
                    blocks: false,
                    lead: self.ask_lead(&a.ask),
                    gone: None,
                    send_back: self.sent_back_to(&a.ask),
                }),
                AskState::Withdrawn(_) => None,
            })
            .collect()
    }

    /// `InboxItem::send_back` of `ask`. An allow list: merge approval, where "decide this
    /// yourself" would read as a yes, an unknown rule and none have no such button.
    fn sent_back_to(&self, ask: &Ask) -> Option<String> {
        let rule = ask.rule.as_deref().unwrap_or_default().trim();
        (crate::decide::chat_may_close(rule))
            .then(|| self.decides_sent_back(ask))
            .flatten()
    }

    /// Who decides `ask` once the operator sends it back (#2881), for the button and the tells
    /// alike: an implementer's lead where an agent holds that place now, else the asker. With
    /// that one gone or stopped on its account, the next one up. `None`: a host asked, or
    /// nobody is up.
    pub(crate) fn decides_sent_back(&self, ask: &Ask) -> Option<String> {
        if ask.by.starts_with("host:") {
            return None;
        }
        let role = self.roles.get(&ask.by);
        let lead = (role.filter(|r| r.level == Level::Implementer))
            .and_then(|r| r.lead.as_deref())
            .filter(|l| *l == COORDINATOR || crate::event::is_agent_id(l));
        let first = match lead {
            Some(lead) => self.recipient(lead),
            None => Some(ask.by.as_str()),
        };
        let first = first.map(|a| self.running_now(a));
        first
            .filter(|a| self.agents.contains_key(a) && !self.stopped_on_account(a))
            .or_else(|| self.next_up(&ask.by, |_| false))
    }

    /// `ask`'s asker is down, and no agent that is up took its place by a rename or a handoff.
    /// A host's escalation has no agent to lose.
    fn asker_gone(&self, ask: &Ask) -> Option<AskerGone> {
        let present = !crate::event::is_agent_id(&ask.by)
            || self.agents.contains_key(&self.running_now(&ask.by));
        (!present).then(|| AskerGone {
            to: self.next_up(&ask.by, |_| false),
            finished: ask.task.as_deref().is_some_and(|t| {
                let t = self.renamed_to(t).map_or(t, String::as_str);
                self.tasks.get(t).is_some_and(|t| t.state().is_terminal())
            }),
        })
    }

    /// The next one up from `by` who can take an answer (#1350): its leads, nearest first, then
    /// its spawn's, then the coordinator; up, not stopped on its account, and not `told` yet.
    pub fn next_up(&self, by: &str, told: impl Fn(&str) -> bool) -> Option<String> {
        let spawned = self.tree_lead(by);
        self.chain(by)
            .into_iter()
            .chain(spawned.as_deref())
            .filter_map(|l| self.recipient(l))
            .chain(self.coordinator())
            .find(|to| {
                *to != by
                    && self.agents.contains_key(to)
                    && !self.stopped_on_account(to)
                    && !told(to)
            })
            .map(str::to_string)
    }

    /// Who runs the work `ask` is about, now (#1252): its `lead`, else the lead (or, with none,
    /// the owner, unless that is the root) of the task its `reference` names; either followed
    /// through renames and handoffs. The work's title and link come from that task; a reference with no task (a PR)
    /// still links, GitHub sends an issue's address on to the PR of that number.
    pub fn ask_lead(&self, ask: &Ask) -> Option<InboxLead> {
        let work = ask.reference.as_deref().and_then(|r| {
            let (repo, n) = r.split_once('#')?;
            Some((repo, n.parse::<u64>().ok()?))
        });
        let task = work.and_then(|(repo, n)| self.tasks.get(&crate::state::task_id(repo, n)));
        let named = ask
            .lead
            .clone()
            .or_else(|| self.reference_lead(ask.reference.as_deref()))?;
        Some(InboxLead {
            agent: self.running_now(&named),
            title: task.map(|t| t.title.clone()),
            url: task
                .and_then(|t| t.url.clone())
                .or_else(|| work.map(|(repo, n)| format!("https://github.com/{repo}/issues/{n}"))),
            reference: ask.reference.clone(),
        })
    }

    /// The `lead` and `reference` an ask of `me` on `task` carries (#1252). `reference` is as
    /// given, else the task's issue. `lead` is as given; else, when only a reference was given,
    /// left out if its task names one (the reader follows that task); else `me` when it leads
    /// itself, its own lead when it does not, or the task's lead when `me` is the root. An ask
    /// is never held back for a lead: when none of these names one, it is the agent `me`, and
    /// the last value is true.
    pub fn ask_names(
        &self,
        me: &str,
        task: &str,
        lead: Option<String>,
        reference: Option<String>,
    ) -> (Option<String>, Option<String>, bool) {
        let task = self.renamed_to(task).map_or(task, String::as_str);
        let given = reference.is_some();
        let reference = reference.or_else(|| self.issue_ref(task));
        if lead.is_some() {
            return (lead, reference, false);
        }
        if given && self.reference_lead(reference.as_deref()).is_some() {
            return (None, reference, false);
        }
        let of_task = || self.task_lead(self.tasks.get(task)?);
        let lead = match self.roles.get(me).map(|r| r.level) {
            _ if self.is_root(me) => of_task(),
            Some(Level::DomainLead | Level::ImplementationLead) => Some(me.to_string()),
            _ => (self.roles.get(me).and_then(|r| r.lead.clone()))
                .or_else(|| {
                    let l = crate::state::lead_of(self.spawn_of(me)?);
                    // An alias (`coordinator`) nobody holds names no one.
                    self.recipient(&l).map(str::to_string)
                })
                .or_else(of_task),
        };
        let fallback = lead.is_none() && crate::event::is_agent_id(me);
        (
            lead.or_else(|| fallback.then(|| me.to_string())),
            reference,
            fallback,
        )
    }

    /// The `owner/repo#n` of an issue's task: the repository from its link, else from its
    /// owner's spawn.
    fn issue_ref(&self, task: &str) -> Option<String> {
        let (project, n) = crate::state::issue_of(task)?;
        let t = self.tasks.get(task)?;
        let linked = t.url.as_deref().and_then(|u| {
            let mut p = u.strip_prefix("https://github.com/")?.split('/');
            Some(format!("{}/{}", p.next()?, p.next()?))
        });
        let spawned = || {
            let sp = self.spawn_of(t.owner_or_last_owner()?)?;
            Some(sp.request.repo.clone())
        };
        let repo = linked
            .or_else(spawned)
            .filter(|r| crate::state::task_project(r) == project)?;
        Some(format!("{repo}#{n}"))
    }

    /// The [`State::task_lead`] of the task `reference` names.
    fn reference_lead(&self, reference: Option<&str>) -> Option<String> {
        let (repo, n) = reference?.split_once('#')?;
        let id = crate::state::task_id(repo, n.parse().ok()?);
        self.task_lead(self.tasks.get(&id)?)
    }

    /// Who leads `t`: its lead, else its owner, unless that is the root coordinator. The root
    /// owns the tasks it raises other agents' questions on (`task:decisions/*`), so its name
    /// there says nothing about who runs the work.
    fn task_lead(&self, t: &Task) -> Option<String> {
        t.lead.clone().or_else(|| {
            let owner = t.owner()?;
            (!self.is_root(&self.running_now(owner))).then(|| owner.to_string())
        })
    }

    /// The agent that runs `agent`'s work now: through renames, and through handoffs.
    pub fn running_now(&self, agent: &str) -> String {
        let id = self.current(agent);
        self.successors.get(id).map_or(id, String::as_str).into()
    }

    /// Who has the work of the agent a process was started by: it outlives a rename and a
    /// handover, and keeps the id it was started with (#3083).
    pub fn now_named(&self, id: &str) -> String {
        match self.agents.contains_key(id) {
            true => id.into(),
            false => self.running_now(id),
        }
    }

    /// Whether a seat in a queue of `a`'s host is `id`'s (#3066): the one agent its host named
    /// for it, else everybody whose tree it runs in. A reviewer in its author's tree is not
    /// charged for the author's job.
    pub fn charges(&self, id: &str, a: &Agent, seat: &Hold) -> bool {
        match &seat.agent {
            Some(by) => self.now_named(by) == id,
            None => self.runs_in_tree_of(a, seat),
        }
    }

    /// Whether a seat of another agent, or of one that is gone, is in the tree a retire of `id`
    /// would take: the tree is not to go from under it (#3066). A reviewer that borrows its
    /// author's tree, and an agent in place, leave theirs standing.
    pub fn others_seat_in_own_tree(&self, id: &str, a: &Agent, seat: &Hold) -> bool {
        let stays = |sp: &Spawn| sp.request.in_place || borrowed(self, sp);
        !self.charges(id, a, seat)
            && self.runs_in_tree_of(a, seat)
            && !find_spawn(self, id).is_some_and(stays)
    }

    fn runs_in_tree_of(&self, a: &Agent, seat: &Hold) -> bool {
        seat.cwd.as_deref().is_some_and(|c| {
            worktree_of(self, a).is_some_and(|(_, w)| {
                c.strip_prefix(w.state.path.as_str())
                    .is_some_and(|r| r.is_empty() || r.starts_with('/'))
            })
        })
    }

    /// Whether answering `ask` unblocks work: a host's escalation (a stall only a person can
    /// clear), or its task is in the `blocked_by` of another task that is still open.
    pub fn ask_blocks(&self, ask: &Ask) -> bool {
        ask.cause.is_some() && !ask.no_stall()
            || ask.task.as_ref().is_some_and(|t| {
                self.tasks.values().any(|o| {
                    o.blocked_by.contains(t) && !matches!(o.phase, TaskPhase::Finished { .. })
                })
            })
    }

    /// Who has the answer of `ask` now: the last one it was sent to.
    fn holder(&self, ask: &str, a: &Answered) -> String {
        self.answer_tells(ask, a)
            .last()
            .map_or_else(|| a.ask.by.clone(), |(_, m)| m.to.clone())
    }

    /// The doorbells that carried the operator's answer of `ask` as it stands: the one to the
    /// asker, then each the hub handed on (#1350), oldest first.
    pub fn answer_tells<'a>(&'a self, ask: &str, a: &Answered) -> Vec<(&'a String, &'a Msg)> {
        let mut tells: Vec<(&String, &Msg)> = self
            .mail
            .iter()
            .map(|(id, m)| (id, &m.msg))
            .filter(|(_, m)| m.carries_answer_of(a) && m.reference == ask && m.since >= a.at)
            .collect();
        tells.sort_by_key(|(id, m)| (m.since, *id));
        tells
    }

    /// The host saw `tell` taken, or its recipient read it. Whoever takes a doorbell that carries
    /// an answer, the asker or one it was handed on to, acks the answer (#1350).
    pub(super) fn answer_taken(&mut self, tell: &str, at: DateTime<Utc>) {
        let answer = self.mail.get(tell).map(|m| &m.msg).and_then(|m| {
            let a = match self.asks.get(&m.reference)? {
                AskState::Answered(a) => a,
                AskState::Pending(p) => p.prior.as_deref()?,
                _ => return None,
            };
            (m.carries_answer_of(a) && m.since >= a.at).then(|| a.msg.clone())
        });
        let msg = answer.as_deref().unwrap_or(tell);
        for a in self.asks.values_mut() {
            if let Some(next) = a.next(&AskMove::Delivered { msg, at }) {
                *a = next;
            }
        }
    }

    /// The Inbox in the order a person answers it (#1239): open asks that block work, then the
    /// other open ones, each oldest first, then the asks marked not urgent, then the answered
    /// ones, newest answer first. The board sorts its cards the same way.
    pub fn inbox_ordered(&self) -> Vec<InboxItem> {
        let mut items = self.inbox();
        items.sort_by_key(|i| match &i.answer {
            None => (
                0,
                i.ask.not_urgent,
                !i.blocks,
                i.ask.since.timestamp_millis(),
            ),
            Some(a) => (1, false, false, -a.at.timestamp_millis()),
        });
        items
    }
}

impl State {
    /// Who was told of a claim: the tells of its write, which name the claimed answer in `re`.
    pub(super) fn note_claim_told(&mut self, answer: &str, to: &str) {
        let claimed = self.asks.values_mut().find_map(|ask| match ask {
            AskState::Answered(a) if a.event.as_deref() == Some(answer) => Some(a),
            _ => None,
        });
        if let Some(a) = claimed.filter(|a| a.claimed_at.is_some())
            && !a.claimed_to.iter().any(|t| t == to)
        {
            a.claimed_to.push(to.to_string());
        }
    }

    /// The fold of the events only asks read: an ask raised, answered or withdrawn, and an
    /// answer held or undone.
    /// Moved verbatim from `fold_one`, in the order it held them; `fold_one` calls it for these
    /// variants only.
    pub(super) fn fold_asks(&mut self, e: &Event, k: &Known) {
        let ts = e.ts;
        match k {
            Known::AskRaised(d) => {
                // A card passes on what its writer may answer; the operator's card alone does.
                if d.addressee.is_none() {
                    for id in &d.passes {
                        let may = (self.asks.get(id))
                            .is_some_and(|a| self.may_answer(&e.actor.id, a.ask()));
                        if may
                            && let Some(ask) = self.asks.get_mut(id)
                            && let Some(next) = ask.next(&AskMove::Passed { card: &e.id })
                        {
                            *ask = next;
                        }
                    }
                }
                self.asks.insert(
                    e.id.clone(),
                    AskState::Open(Ask {
                        project: e.project.clone(),
                        task: e.task.clone(),
                        by: e.actor.id.clone(),
                        question: d.question.clone(),
                        options: d.options.clone(),
                        recommendation: d.recommendation.clone(),
                        context: d.context.clone(),
                        cause: d.cause.clone(),
                        note_options: d.note_options.clone(),
                        not_urgent: d.not_urgent,
                        lead: d.lead.clone(),
                        reference: d.reference.clone(),
                        rule: d.rule.clone(),
                        why: d.why.clone(),
                        addressee: d.addressee.clone(),
                        passes: d.passes.clone(),
                        merge_yes: d.merge_yes.clone(),
                        builds: d.builds.clone(),
                        reminder: Reminder::default(),
                        since: ts,
                    }),
                );
                if e.actor.kind == ActorKind::Host
                    && d.cause
                        .as_deref()
                        .is_some_and(|c| c.starts_with("root-idle@"))
                {
                    self.carded_for = self.coordinator_work_ids(ts);
                }
            }
            Known::AskAnswered(d) => {
                let agent = (e.actor.kind == ActorKind::Agent).then_some(e.actor.id.as_str());
                if let Some(re) = &e.re
                    && agent.is_none_or(|w| {
                        (self.asks.get(re)).is_some_and(|a| self.may_answer(w, a.ask()))
                    })
                    && let Some(ask) = self.asks.get_mut(re)
                    && let Some(mut next) = ask.next(&AskMove::Answered { d, agent, at: ts })
                {
                    if let AskState::Answered(a) = &mut next {
                        a.event = Some(e.id.clone());
                    }
                    *ask = next;
                    self.note_agreed(re, ts);
                }
            }
            // The first claim counts; one of an answer that is not kept changes nothing.
            Known::DecisionClaimed(d) if e.actor.kind == ActorKind::Human => {
                let claimed = self.asks.values_mut().find_map(|ask| match ask {
                    AskState::Answered(a) if a.event.is_some() && a.event == e.re => Some(a),
                    _ => None,
                });
                if let Some(a) = claimed
                    && a.by.is_some()
                    && a.claimed_at.is_none()
                {
                    a.claimed_at = Some(ts);
                    a.claimed_words = d.words.clone();
                }
            }
            Known::AskWithdrawn(d) => {
                if let Some(re) = &e.re
                    && let Some(ask) = self.asks.get_mut(re)
                    && let Some(next) = ask.next(&AskMove::Withdrawn {
                        reason: &d.reason,
                        answer: d.answer.as_deref(),
                        by: &e.actor.id,
                        at: ts,
                    })
                {
                    *ask = next;
                    if matches!(ask, AskState::Withdrawn(_)) {
                        for other in self.asks.values_mut() {
                            // Answered in chat: the questions are closed with that answer, not
                            // put back to the lead as if nobody had answered.
                            let moved = match other {
                                AskState::Passed(p) if p.card == *re && d.answer.is_some() => other
                                    .next(&AskMove::Withdrawn {
                                        reason: &d.reason,
                                        answer: d.answer.as_deref(),
                                        by: &e.actor.id,
                                        at: ts,
                                    }),
                                _ => other.next(&AskMove::Returned { card: re }),
                            };
                            if let Some(next) = moved {
                                *other = next;
                            }
                        }
                    }
                }
            }
            Known::AnswerHeld(d) => {
                if let Some(re) = &e.re
                    && let Some(ask) = self.asks.get_mut(re)
                    && let Some(next) = ask.next(&AskMove::Held {
                        held: &e.id,
                        d,
                        by: &e.actor.id,
                        at: ts,
                    })
                {
                    *ask = next;
                }
            }
            Known::AnswerUndone(d) => {
                if let Some(re) = &e.re
                    && let Some(ask) = self.asks.get_mut(re)
                    && let Some(next) = ask.next(&AskMove::Undone {
                        held: &d.held,
                        at: ts,
                    })
                {
                    *ask = next;
                }
            }
            _ => {}
        }
    }
}

/// A command the operator is to run travels as a line of the ask's `context` (#1641), so it
/// needs no event field: `$ <machine>: <command>`, or `$ <command>` written by hand. The board
/// reads it the same way (`web/src/inbox.ts`).
const COMMAND_MARK: &str = "$ ";

/// The context line `agent-fleet ask --run` writes.
pub fn command_line(machine: &str, command: &str) -> String {
    format!("{COMMAND_MARK}{machine}: {command}")
}

/// The machine, when the line names one, and the command of a command line.
pub fn parse_command_line(line: &str) -> Option<(Option<&str>, &str)> {
    let rest = line
        .strip_prefix(COMMAND_MARK)?
        .trim_end_matches([' ', '\r']);
    let (machine, command) = match rest.split_once(": ") {
        Some((m, c)) if !m.is_empty() && !m.contains(char::is_whitespace) => (Some(m), c),
        _ => (None, rest),
    };
    let command = command.trim_start_matches(' ');
    (!command.is_empty()).then_some((machine, command))
}

/// A character a reader does not see, or that reorders what is around it: a control character,
/// any space but the plain one, a format or default-ignorable character. In a command the
/// operator copies, what is read would not be what runs.
pub fn is_hidden_char(c: char) -> bool {
    c.is_control()
        || (c.is_whitespace() && c != ' ')
        || matches!(u32::from(c),
            0xad | 0x34f | 0x600..=0x605 | 0x61c | 0x6dd | 0x70f | 0x890..=0x891 | 0x8e2
            | 0x115f..=0x1160 | 0x17b4..=0x17b5 | 0x180b..=0x180f | 0x200b..=0x200f
            | 0x202a..=0x202e | 0x2060..=0x206f | 0x2800 | 0x3164 | 0xfe00..=0xfe0f | 0xfeff
            | 0xffa0 | 0xfff0..=0xfffb | 0x110bd | 0x110cd | 0x13430..=0x1343f
            | 0x1bca0..=0x1bca3 | 0x1d173..=0x1d17a | 0xe0000..=0xe0fff)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// #1641: what `ask --run` writes is what the readers take back, and a hand-written line
    /// names no machine.
    #[test]
    fn a_command_line_reads_back_and_other_lines_are_text() {
        let line = command_line("laptop", "git commit -m 'a: b'");
        assert_eq!(
            parse_command_line(&line),
            Some((Some("laptop"), "git commit -m 'a: b'"))
        );
        assert_eq!(parse_command_line("$ kill 1 2\r"), Some((None, "kill 1 2")));
        assert_eq!(parse_command_line("$ echo a: b"), Some((None, "echo a: b")));
        for text in ["kill 1 2", "$5 a seat", " $ ls", "$ ", "$ laptop:  "] {
            assert!(
                parse_command_line(text).is_none_or(|(_, c)| c == "laptop:"),
                "{text}"
            );
        }
    }
    use crate::event::*;
    use crate::state::tests::{agent_ev, ev, role, role_led};

    fn host_ev(body: Known) -> Event {
        ev(ActorKind::Host, body).into_event()
    }

    fn raised(question: &str) -> AskRaised {
        AskRaised {
            goal_yes: None,
            addressee: None,
            passes: vec![],
            merge_yes: None,
            builds: None,
            note_options: vec![],
            not_urgent: false,
            rule: None,
            why: None,
            lead: None,
            reference: None,
            question: question.into(),
            options: vec![],
            recommendation: None,
            context: None,
            cause: None,
        }
    }

    /// #2823: `decision.claimed` marks the answer it names, once, and only a lead's.
    #[test]
    fn a_claimed_decision_marks_a_leads_answer_once_and_no_other() {
        let at = |mut e: Event, m: i64| {
            e.ts = chrono::DateTime::UNIX_EPOCH + chrono::Duration::minutes(m);
            e
        };
        let lead = "agent:h/s/lead";
        let mut s = State::default();
        let mut card = agent_ev(Known::AskRaised(AskRaised {
            addressee: Some(lead.into()),
            ..raised("which?")
        }));
        card.actor.id = "agent:h/s/a".into();
        let card = at(card.into_event(), 1);
        s.apply(&card);
        let mut answer = ev(
            ActorKind::Agent,
            Known::AskAnswered(AskAnswered {
                said: None,
                rule: None,
                why: None,
                avoidable: None,
                answer: "this one".into(),
                approve: false,
                approves: None,
                msg: "m".into(),
            }),
        );
        answer.actor.id = lead.into();
        answer.re = Some(card.id.clone());
        let answer = at(answer.into_event(), 2);
        s.apply(&answer);
        let claim = |re: &str, kind, m| {
            let mut claim = ev(kind, Known::DecisionClaimed(Default::default()));
            claim.re = Some(re.into());
            at(claim.into_event(), m)
        };
        let claimed = |s: &State| s.asks[&card.id].answered().unwrap().claimed_at;
        let before = s.clone();
        s.apply(&claim(&card.id, ActorKind::Human, 3));
        s.apply(&claim("unknown", ActorKind::Human, 3));
        s.apply(&claim(&answer.id, ActorKind::Agent, 3));
        assert_eq!(s.asks, before.asks, "none of these names a claim");
        s.apply(&claim(&answer.id, ActorKind::Human, 4));
        let first = claimed(&s);
        assert_eq!(first, Some(at(answer.clone(), 4).ts));
        s.apply(&claim(&answer.id, ActorKind::Human, 5));
        assert_eq!(claimed(&s), first);

        // The words come with the claim, and who was told with the tells that name the answer.
        let tell = |to: &str, re: Option<&str>| {
            let mut tell = ev(
                ActorKind::Human,
                Known::MsgSent(MsgSent {
                    to: to.into(),
                    kind: "DECIDE".into(),
                    reference: "press:p".into(),
                    text: "t".into(),
                    closes: Vec::new(),
                    group: None,
                    answer_by: None,
                }),
            );
            tell.re = re.map(str::to_string);
            at(tell.into_event(), 6)
        };
        s.apply(&tell("agent:h/s/other", None));
        s.apply(&tell("agent:h/s/other", Some(&card.id)));
        s.apply(&tell(lead, Some(&answer.id)));
        let kept = s.asks[&card.id].answered().unwrap();
        assert_eq!(kept.claimed_to, [lead]);

        // A snapshot from before the two fields loads.
        let mut old = serde_json::to_value(kept).unwrap();
        for field in ["claimed_to", "claimed_words"] {
            old.as_object_mut().unwrap().remove(field);
        }
        let old: Answered = serde_json::from_value(old).unwrap();
        assert_eq!((old.claimed_words, old.claimed_to), (None, Vec::new()));
    }

    #[test]
    fn the_reminder_table_lists_every_legal_move_and_no_other() {
        let at = chrono::Utc::now();
        let tell = || Some("t".to_string());
        let states = [
            Reminder::Asked { tell: None },
            Reminder::Asked { tell: tell() },
            Reminder::Reminded {
                tell: tell(),
                at: Some(at),
            },
            Reminder::Raised {
                tell: "t".into(),
                at,
            },
            Reminder::Escalated {
                tell: tell(),
                at: Some(at),
            },
        ];
        let rang = |middle| ReminderMove::Rang {
            tell: "t",
            at,
            middle,
        };
        let moves = [ReminderMove::Carried { tell: "t" }, rang(false), rang(true)];
        // (from, move) -> to
        let legal = [
            (0, 0, 1),
            (0, 1, 2),
            (0, 2, 2),
            (1, 1, 2),
            (1, 2, 2),
            (2, 1, 4),
            (2, 2, 3),
            (3, 1, 4),
        ];
        for (from, state) in states.iter().enumerate() {
            for (m, step) in moves.iter().enumerate() {
                let want = (legal.iter())
                    .find(|(f, v, _)| (*f, *v) == (from, m))
                    .map(|(_, _, to)| states[*to].clone());
                assert_eq!(state.next(step), want, "{from} {m}");
            }
        }
    }

    const ROOT: &str = "agent:h/s/root";
    const LEAD: &str = "agent:h/s/lead";
    const ASKER: &str = "agent:h/s/a";

    fn minute(at: i64) -> DateTime<Utc> {
        "2026-01-05T10:00:00Z".parse::<DateTime<Utc>>().unwrap() + chrono::Duration::minutes(at)
    }

    fn at(mut e: Event, mins: i64) -> Event {
        e.ts = minute(mins);
        e
    }

    /// A root, a lead, an implementer and its question at minute 0, carried by the tell `tell`.
    fn asked() -> (State, String) {
        let mut log = vec![
            role(ROOT, Level::RootCoordinator),
            role_led(ASKER, Level::Implementer, Some(LEAD)),
        ];
        for id in [ROOT, LEAD, ASKER] {
            log.push(at(
                host_ev(Known::AgentUp(AgentUp {
                    agent: id.into(),
                    host: "h".into(),
                    kind: None,
                    state: AgentState::Idle,
                    pane: None,
                })),
                -60,
            ));
        }
        let mut ask = agent_ev(Known::AskRaised(AskRaised {
            addressee: Some(LEAD.into()),
            ..raised("q")
        }));
        ask.actor.id = ASKER.into();
        let ask = at(ask.into_event(), 0);
        let id = ask.id.clone();
        log.push(ask);
        let mut s = State::default();
        for e in &log {
            s.apply(e);
        }
        (s, id)
    }

    fn tell(to: &str, kind: &str, reference: &str, text: &str, re: Option<&str>) -> Event {
        let body = Known::MsgSent(MsgSent {
            to: to.into(),
            kind: kind.into(),
            reference: reference.into(),
            text: text.into(),
            closes: Vec::new(),
            group: None,
            answer_by: None,
        });
        let kind = match re {
            Some(_) => ActorKind::Host,
            None => ActorKind::Agent,
        };
        let mut e = ev(kind, body);
        e.actor.id = if re.is_some() { "host:h" } else { ASKER }.into();
        e.re = re.map(str::to_string);
        e.into_event()
    }

    fn rung(s: &State, ask: &str, mins: i64) -> Option<String> {
        let min = chrono::Duration::minutes(5);
        (s.asks_to_ring("agent:h/s/", minute(mins), min).into_iter())
            .find(|(id, ..)| *id == ask)
            .map(|(_, to, _)| to)
    }

    fn put_mail(s: &mut State, id: &str, delivered: Option<i64>) {
        let msg = crate::state::Msg {
            from: ASKER.into(),
            to: LEAD.into(),
            kind: "ASK".into(),
            reference: "r".into(),
            text: "q".into(),
            since: minute(0),
        };
        let mail = match delivered {
            Some(m) => Mail::delivered(msg, minute(m), 1),
            None => Mail::sent(msg),
        };
        s.mail.insert(id.into(), mail);
    }

    /// #2823: the term runs from the delivery of the tell that carries the question, begins again
    /// when a turn of the one rung ends, and is over three terms after the question anyway.
    #[test]
    fn a_reminder_waits_for_the_delivery_and_for_the_end_of_a_turn() {
        let (mut s, ask) = asked();
        let put = tell(LEAD, "ASK", &ask, "q", None);
        s.apply(&at(put.clone(), 0));
        let carried = Reminder::Asked {
            tell: Some(put.id.clone()),
        };
        assert_eq!(s.asks[&ask].ask().reminder, carried);
        put_mail(&mut s, &put.id, None);
        assert_eq!(rung(&s, &ask, 14), None, "not delivered");
        assert_eq!(rung(&s, &ask, 15).as_deref(), Some(LEAD), "three terms");
        put_mail(&mut s, &put.id, Some(3));
        assert_eq!(rung(&s, &ask, 7), None);
        assert_eq!(rung(&s, &ask, 8).as_deref(), Some(LEAD));
        let turn = |state, mins| {
            let body = Known::AgentState(AgentStateChanged {
                agent: LEAD.into(),
                state,
                session: None,
                bg_job: None,
            });
            at(host_ev(body), mins)
        };
        s.apply(&turn(AgentState::Working, 4));
        assert_eq!(rung(&s, &ask, 14), None, "a long turn stops the term");
        assert_eq!(rung(&s, &ask, 15).as_deref(), Some(LEAD));
        s.apply(&turn(AgentState::Idle, 9));
        assert_eq!(rung(&s, &ask, 13), None);
        assert_eq!(rung(&s, &ask, 14).as_deref(), Some(LEAD));

        // The reminder's own tell carries the question from here on; then the root, once.
        let again = tell(LEAD, STILL_WAITING, &ask, "q", Some(&ask));
        s.apply(&at(again.clone(), 14));
        put_mail(&mut s, &again.id, Some(15));
        assert_eq!(rung(&s, &ask, 19), None);
        assert_eq!(rung(&s, &ask, 20).as_deref(), Some(ROOT));
        s.apply(&at(tell(ROOT, STILL_WAITING, &ask, "q", Some(&ask)), 20));
        assert!(matches!(
            s.asks[&ask].ask().reminder,
            Reminder::Escalated { .. }
        ));
        assert_eq!(rung(&s, &ask, 999), None);
    }

    /// #2823: an answer to a merge card stays while its pull request is open, then goes like any
    /// other; one of another rule, or of a pull request the state does not know, goes as before.
    #[test]
    fn a_merge_answer_stays_while_its_pull_request_is_open() {
        let answered = |rule: &str, pr: &str, end: &str| {
            let (mut s, _) = asked();
            let mut card = agent_ev(Known::AskRaised(AskRaised {
                rule: Some(rule.into()),
                reference: Some(pr.into()),
                ..raised("merge?")
            }));
            card.actor.id = ROOT.into();
            let card = at(card.into_event(), 1);
            s.apply(&card);
            let mut answer = ev(
                ActorKind::Human,
                Known::AskAnswered(AskAnswered {
                    said: None,
                    rule: None,
                    why: None,
                    avoidable: None,
                    answer: "no".into(),
                    approve: false,
                    approves: None,
                    msg: "m".into(),
                }),
            );
            if end != "answered" {
                let words = (end == "withdrawn with words").then(|| "no".into());
                answer = ev(
                    ActorKind::Agent,
                    Known::AskWithdrawn(AskWithdrawn {
                        answer: words,
                        reason: "r".into(),
                        standing: None,
                        quoted: None,
                    }),
                );
                answer.actor.id = ROOT.into();
            } else {
                answer.actor.id = crate::event::BOARD_ACTOR.into();
            }
            answer.re = Some(card.id.clone());
            s.apply(&at(answer.into_event(), 2));
            assert!(s.asks[&card.id].open().is_none());
            (s, card.id)
        };
        let pr = |s: &mut State, phase, mins| {
            let body = Known::PrState(crate::event::PrState {
                repo: "o/r".into(),
                pr: 7,
                state: phase,
                head: Some("a".repeat(40)),
                checks: None,
                review: None,
                mergeable: None,
                ci: None,
                title: None,
            });
            s.apply(&at(host_ev(body), mins));
        };
        // 25 hours after the card ended, its answer never read.
        let later = 25 * 60 + 2;
        let merged = crate::event::PrPhase::Merged;
        let ready = |s: &mut State, mins| {
            let ready = format!("o/r#7 done {}", "a".repeat(40));
            s.apply(&at(tell(ROOT, "READY", "o/r#7", &ready, None), mins));
            assert!(s.open_pr("o/r", 7).is_some());
        };
        for (rule, reference, end, kept) in [
            ("Merge Approval", "O/R#7", "answered", true),
            ("merge approval", "o/r#pr7", "answered", true),
            ("merge approval", "o/r#7", "withdrawn with words", true),
            ("merge approval", "o/r#7", "withdrawn", false),
            ("money", "o/r#7", "answered", false),
        ] {
            // The card is answered before the READY, or after it.
            for ready_first in [true, false] {
                let (mut s, card) = answered(rule, reference, end);
                if ready_first {
                    ready(&mut s, 3);
                }
                pr(&mut s, crate::event::PrPhase::Open, later);
                assert_eq!(s.asks.contains_key(&card), kept, "{rule} {reference} {end}");
                if !ready_first {
                    ready(&mut s, later);
                }
                pr(&mut s, merged, later + 1);
                assert!(!s.asks.contains_key(&card), "{rule} {reference} {end}");
            }
        }
        // A card of several merges stays for the one that is still open.
        for other_open in [true, false] {
            let (mut s, card) = answered("merge approval", "o/r#8", "answered");
            let mark = serde_json::json!({"option": "yes", "merges": [
                {"repo": "o/r", "pr": 8, "head": "a".repeat(40)},
                {"repo": "o/r", "pr": 7, "head": "a".repeat(40)}]});
            match s.asks.get_mut(&card).unwrap() {
                AskState::Answered(a) => a.ask.merge_yes = serde_json::from_value(mark).unwrap(),
                other => panic!("{other:?}"),
            }
            pr(
                &mut s,
                if other_open {
                    crate::event::PrPhase::Open
                } else {
                    merged
                },
                3,
            );
            // Over the 30 days of `o/r#8`, which the state does not know.
            pr(
                &mut s,
                if other_open {
                    crate::event::PrPhase::Open
                } else {
                    merged
                },
                31 * 24 * 60,
            );
            assert_eq!(s.asks.contains_key(&card), other_open);
        }
        // Where an issue and a pull request are numbered apart, `#7` names the issue: as any
        // other card.
        let (mut s, card) = answered("merge approval", "o/r#7", "answered");
        ready(&mut s, 3);
        s.numbers_apart.insert("o/r".into());
        pr(&mut s, crate::event::PrPhase::Open, later);
        assert!(!s.asks.contains_key(&card));
        // A pull request the state does not know: 30 days.
        let (mut s, card) = answered("merge approval", "o/r#8", "answered");
        pr(&mut s, crate::event::PrPhase::Open, later);
        assert!(s.asks.contains_key(&card));
        pr(&mut s, merged, 30 * 24 * 60 + 3);
        assert!(!s.asks.contains_key(&card));
    }

    /// #2823: the coordinator is silent once it had the question for a whole term: after a
    /// reminder to it, or after the second ring.
    #[test]
    fn the_coordinator_is_silent_after_a_term_with_the_question() {
        let (mut s, ask) = asked();
        let silent = |s: &State, mins| s.coordinator_silent_since(&ask, minute(mins));
        assert_eq!(silent(&s, 500), None);
        s.apply(&at(tell(LEAD, STILL_WAITING, &ask, "q", Some(&ask)), 10));
        assert_eq!(silent(&s, 500), None, "the lead has it");
        let second = at(tell(ROOT, STILL_WAITING, &ask, "q", Some(&ask)), 20);
        s.apply(&second);
        put_mail(&mut s, &second.id, Some(22));
        assert_eq!(silent(&s, 31), None);
        assert_eq!(silent(&s, 32), Some(minute(22)));
        let back: State = serde_json::from_value(serde_json::to_value(&s).unwrap()).unwrap();
        assert_eq!(silent(&back, 32), Some(minute(22)));
        let mut old = serde_json::to_value(&s).unwrap();
        old["asks"][&ask]
            .as_object_mut()
            .unwrap()
            .remove("reminder");
        let old: State = serde_json::from_value(old).unwrap();
        assert_eq!(silent(&old, 500), None, "no time of the ring is known");

        let (mut s, ask) = asked();
        s.apply(&at(
            host_ev(Known::AgentDown(crate::event::AgentDown {
                agent: LEAD.into(),
                reason: None,
                session: None,
            })),
            1,
        ));
        let first = at(tell(ROOT, STILL_WAITING, &ask, "q", Some(&ask)), 10);
        s.apply(&first);
        put_mail(&mut s, &first.id, Some(10));
        assert_eq!(s.coordinator_silent_since(&ask, minute(19)), None);
        assert_eq!(
            s.coordinator_silent_since(&ask, minute(20)),
            Some(minute(10))
        );
    }

    /// #2823: with a project lead named, a question goes on to it before the coordinator, and it
    /// may answer. Where the lead it waits on is the project lead, nothing is added.
    #[test]
    fn a_project_lead_is_the_level_between_the_lead_and_the_coordinator() {
        const TOP: &str = "agent:h/s/top";
        let named = |lead: &str| {
            let mut e = agent_ev(Known::ProjectLead(crate::event::ProjectLead {
                project: "p".into(),
                lead: Some(lead.into()),
            }));
            e.actor.id = ROOT.into();
            e.into_event()
        };
        let (mut s, ask) = asked();
        s.asks
            .get_mut(&ask)
            .map(|a| match a {
                AskState::Open(a) => a.project = "p".into(),
                _ => unreachable!(),
            })
            .unwrap();
        s.apply(&host_ev(Known::AgentUp(AgentUp {
            agent: TOP.into(),
            host: "h".into(),
            kind: None,
            state: AgentState::Idle,
            pane: None,
        })));
        let may = |s: &State| s.may_answer(TOP, s.asks[&ask].ask());
        assert!(!may(&s));
        let mut same = s.clone();
        s.apply(&named(TOP));
        assert!(may(&s));
        // All agents have been idle since before the question.
        let late = |s: &State, n| rung(s, &ask, n);
        assert_eq!(late(&s, 100).as_deref(), Some(LEAD));
        s.apply(&at(tell(LEAD, STILL_WAITING, &ask, "q", Some(&ask)), 100));
        assert_eq!(late(&s, 200).as_deref(), Some(TOP));
        s.apply(&at(tell(TOP, STILL_WAITING, &ask, "q", Some(&ask)), 200));
        let wire = serde_json::to_value(&s).unwrap();
        assert_eq!(wire["asks"][&ask]["rung_lead"], true);
        assert!(wire["asks"][&ask].get("rung_root").is_none());
        assert_eq!(late(&s, 300).as_deref(), Some(ROOT));
        s.apply(&at(tell(ROOT, STILL_WAITING, &ask, "q", Some(&ask)), 300));
        assert!(matches!(
            s.asks[&ask].ask().reminder,
            Reminder::Escalated { .. }
        ));

        same.apply(&named(LEAD));
        same.apply(&at(tell(LEAD, STILL_WAITING, &ask, "q", Some(&ask)), 100));
        assert_eq!(rung(&same, &ask, 200).as_deref(), Some(ROOT));
    }

    /// `tell <x> ASK` names the question only in the words the answerer is given.
    #[test]
    fn a_tell_that_asks_carries_the_question_its_words_name() {
        let (mut s, ask) = asked();
        let text = format!("q {}", crate::state::how_to_answer(&ask));
        let put = tell(LEAD, "ASK", "o/r#1", &text, None);
        s.apply(&put);
        let carried = Reminder::Asked {
            tell: Some(put.id.clone()),
        };
        assert_eq!(s.asks[&ask].ask().reminder, carried);
    }

    /// The wire rule: the two flags are written on, a state without `reminder` is what they mean,
    /// and one log folds to the flags the last release set for it (its rule: each `STILL-WAITING`
    /// sets `rung_lead`, or `rung_root` where that one is set).
    #[test]
    fn the_flags_of_an_older_binary_are_written_and_read() {
        let (mut s, ask) = asked();
        let (mut old_lead, mut old_root) = (false, false);
        for n in 0..4 {
            let wire = serde_json::to_value(&s).unwrap();
            let w = &wire["asks"][&ask];
            assert_eq!(w["rung_lead"].as_bool().unwrap_or(false), old_lead, "{n}");
            assert_eq!(w["rung_root"].as_bool().unwrap_or(false), old_root, "{n}");
            // What an older binary writes back has no `reminder`.
            let mut without = wire.clone();
            without["asks"][&ask]
                .as_object_mut()
                .unwrap()
                .remove("reminder");
            let back: State = serde_json::from_value(without).unwrap();
            let want = match (old_lead, old_root) {
                (_, true) => Reminder::Escalated {
                    tell: None,
                    at: None,
                },
                (true, false) => Reminder::Reminded {
                    tell: None,
                    at: None,
                },
                _ => Reminder::default(),
            };
            assert_eq!(back.asks[&ask].ask().reminder, want, "{n}");
            let back: State = serde_json::from_value(wire).unwrap();
            assert_eq!(back.asks[&ask], s.asks[&ask], "{n}");
            s.apply(&tell(LEAD, STILL_WAITING, &ask, "q", Some(&ask)));
            old_root |= old_lead;
            old_lead = true;
        }
    }

    /// #1750: who may answer a question for a lead, whom it waits on, and what the operator
    /// sees of it: folded from events, as the hub replays them.
    #[test]
    fn an_agent_answers_only_a_question_for_it() {
        let (root, lead, asker, other) = (
            "agent:h/s/root",
            "agent:h/s/lead",
            "agent:h/s/a",
            "agent:h/s/x",
        );
        let mut s = State::default();
        s.apply(&role(root, Level::RootCoordinator));
        s.apply(&role_led(asker, Level::Implementer, Some(lead)));
        for id in [root, lead, asker, other] {
            s.apply(&host_ev(Known::AgentUp(AgentUp {
                agent: id.into(),
                host: "h".into(),
                kind: None,
                state: AgentState::Idle,
                pane: None,
            })));
        }
        let by = |who: &str, body: Known| {
            let mut e = agent_ev(body);
            e.actor.id = who.into();
            e.into_event()
        };
        let ask = |to: Option<&str>, passes: Vec<String>| {
            by(
                if passes.is_empty() { asker } else { lead },
                Known::AskRaised(AskRaised {
                    addressee: to.map(Into::into),
                    passes,
                    merge_yes: None,
                    builds: None,
                    ..raised("q")
                }),
            )
        };
        let answer = |who: &str, re: &str, approve: bool| {
            let mut e = by(
                who,
                Known::AskAnswered(AskAnswered {
                    said: None,
                    rule: None,
                    why: None,
                    avoidable: None,
                    answer: "a".into(),
                    approve,
                    approves: None,
                    msg: "m".into(),
                }),
            );
            e.re = Some(re.into());
            e
        };
        let withdraw = |re: &str| {
            let mut e = by(
                lead,
                Known::AskWithdrawn(AskWithdrawn {
                    answer: None,
                    reason: "r".into(),
                    standing: None,
                    quoted: None,
                }),
            );
            e.re = Some(re.into());
            e
        };

        // For the operator: no agent answers it.
        let theirs = ask(None, vec![]);
        s.apply(&theirs);
        s.apply(&answer(lead, &theirs.id, false));
        assert!(s.asks[&theirs.id].open().is_some());

        // For the lead: not on the operator's board, and only the lead or the root answers it.
        let q = ask(Some(lead), vec![]);
        s.apply(&q);
        assert!(!s.inbox().iter().any(|i| i.id == q.id));
        for who in [asker, other] {
            s.apply(&answer(who, &q.id, false));
        }
        s.apply(&answer(lead, &q.id, true));
        assert!(s.asks[&q.id].open().is_some(), "nobody else, no approval");

        // The lead gone: the root; the root gone too: the operator, on the board.
        let waits_on = |s: &State| s.answerer(s.asks[&q.id].ask());
        let down = |agent: &str| {
            host_ev(Known::AgentDown(AgentDown {
                agent: agent.into(),
                reason: None,
                session: None,
            }))
        };
        assert_eq!(waits_on(&s).as_deref(), Some(lead));
        let mut gone = s.clone();
        gone.apply(&down(lead));
        assert_eq!(waits_on(&gone).as_deref(), Some(root));
        gone.apply(&down(root));
        assert_eq!(waits_on(&gone), None);
        assert!(gone.inbox().iter().any(|i| i.id == q.id));

        // Passed on: it waits on the card, comes back when the card is withdrawn, and a card
        // by another agent passes nothing.
        let card = ask(None, vec![q.id.clone()]);
        let mut foreign = card.clone();
        foreign.id = "01J0000000000000000000000X".into();
        foreign.actor.id = other.into();
        s.apply(&foreign);
        assert!(matches!(s.asks[&q.id], AskState::Open(_)));
        s.apply(&card);
        assert!(matches!(&s.asks[&q.id], AskState::Passed(p) if p.card == card.id));
        assert!(!s.inbox().iter().any(|i| i.id == q.id));
        s.apply(&answer(lead, &q.id, false));
        assert!(matches!(s.asks[&q.id], AskState::Passed(_)));
        s.apply(&answer(lead, &card.id, false));
        assert!(
            s.asks[&card.id].open().is_some(),
            "a card is the operator's"
        );
        let wire = serde_json::to_value(&s).unwrap();
        assert!(
            wire["asks"].get(&q.id).is_some(),
            "an older reader sees it open"
        );
        let back: State = serde_json::from_value(wire).unwrap();
        assert_eq!(back.asks[&q.id], s.asks[&q.id]);
        s.apply(&withdraw(&card.id));
        assert!(matches!(s.asks[&q.id], AskState::Open(_)));

        // A lead renamed and a coordinator replaced lose no question; an unanswered one rings the
        // lead again, then the coordinator, once each, and stays the lead's.
        let min = chrono::Duration::minutes(5);
        let t = s.asks[&q.id].ask().since;
        let rings = |s: &State, at: i32| {
            (s.asks_to_ring("agent:h/s/", t + min * at, min).into_iter())
                .filter(|(id, ..)| **id == q.id)
                .map(|(_, to, _)| to)
                .collect::<Vec<_>>()
        };
        let mut r = s.clone();
        assert!(rings(&r, 0).is_empty());
        assert_eq!(rings(&r, 1), [lead]);
        // Another session's host on the same machine rings nothing.
        assert!(r.asks_to_ring("agent:h/t/", t + min, min).is_empty());
        let rang = |tell| ReminderMove::Rang {
            tell,
            at: t + min,
            middle: false,
        };
        r.move_reminder(&q.id, &rang("r1"));
        assert!(rings(&r, 1).is_empty());
        assert_eq!(rings(&r, 2), [root]);
        r.move_reminder(&q.id, &rang("r2"));
        assert!(rings(&r, 9).is_empty());
        r.roles.remove(root);
        r.apply(&role(other, Level::RootCoordinator));
        r.apply(&down(lead));
        assert_eq!(r.answerer(r.asks[&q.id].ask()).as_deref(), Some(other));
        r.renamed.insert(lead.into(), "agent:h/s/lead2".into());
        r.agents
            .insert("agent:h/s/lead2".into(), r.agents[root].clone());
        assert_eq!(
            r.answerer(r.asks[&q.id].ask()).as_deref(),
            Some("agent:h/s/lead2")
        );
        assert!(r.may_answer("agent:h/s/lead2", r.asks[&q.id].ask()));

        // The lead's answer is kept as the lead's, off the board, and the first one stays.
        s.apply(&answer(lead, &q.id, false));
        s.apply(&answer(root, &q.id, false));
        assert_eq!(s.asks[&q.id].answered().unwrap().by.as_deref(), Some(lead));
        assert!(!s.inbox().iter().any(|i| i.id == q.id));
    }

    /// #1415: an asker is gone when it is down and no agent that is up has its place; the card
    /// then says who gets the answer, as the hub hands it on.
    #[test]
    fn an_inbox_card_says_when_its_asker_is_gone() {
        let (root, lead, asker) = ("agent:h/s/root", "agent:h/s/lead", "agent:h/s/a");
        let host = |s: &mut State, body: Known| {
            s.apply(&host_ev(body));
        };
        let up = |s: &mut State, id: &str| {
            host(
                s,
                Known::AgentUp(AgentUp {
                    agent: id.into(),
                    host: "h".into(),
                    kind: None,
                    state: AgentState::Idle,
                    pane: None,
                }),
            );
        };
        let down = |s: &mut State, id: &str| {
            host(
                s,
                Known::AgentDown(AgentDown {
                    agent: id.into(),
                    reason: None,
                    session: None,
                }),
            );
        };
        let mut s = State::default();
        s.apply(&role(root, Level::RootCoordinator));
        s.apply(&role_led(asker, Level::Implementer, Some(lead)));
        for id in [root, lead, asker] {
            up(&mut s, id);
        }
        let now = chrono::Utc::now();
        let work = crate::state::task_for_test("p", "t", TaskState::Working, None, now);
        s.tasks.insert("task:p/1".into(), work);
        s.apply(&agent_ev(Known::AskRaised(raised("q"))).into_event());
        let gone = |s: &State| s.inbox()[0].gone.clone();
        assert_eq!(gone(&s), None, "up");

        down(&mut s, asker);
        let to = |id: &str| {
            Some(AskerGone {
                to: Some(id.into()),
                finished: false,
            })
        };
        assert_eq!(gone(&s), to(lead), "down");
        down(&mut s, lead);
        assert_eq!(gone(&s), to(root), "its lead is down too");
        down(&mut s, root);
        assert_eq!(
            gone(&s),
            Some(AskerGone {
                to: None,
                finished: false
            })
        );
        up(&mut s, root);

        up(&mut s, "agent:h/s/b");
        let mut renamed = s.clone();
        renamed.renamed.insert(asker.into(), "agent:h/s/b".into());
        assert_eq!(gone(&renamed), None, "renamed");
        let mut handed = s.clone();
        handed.successors.insert(asker.into(), "agent:h/s/b".into());
        assert_eq!(gone(&handed), None, "handed over");
        down(&mut handed, "agent:h/s/b");
        assert_eq!(gone(&handed), to(root), "and the successor went down");

        s.tasks.get_mut("task:p/1").unwrap().phase =
            crate::state::task_for_test("p", "t", TaskState::Completed, None, now).phase;
        assert!(gone(&s).unwrap().finished);

        let mut waiter = crate::state::task_for_test("p", "w", TaskState::Working, None, now);
        waiter.blocked_by.insert("task:p/1".into());
        s.tasks.insert("task:p/2".into(), waiter);
        let card = &s.inbox()[0];
        assert!(card.blocks && card.gone.is_some(), "gone and blocking");
        let json = serde_json::to_value(card).unwrap();
        assert_eq!(json["gone"]["to"], root);
    }

    /// #1239, wire rule step 1: an `ask.raised` without the new fields reads, a writer of today
    /// writes none of them, and a newer writer's `note_options` and `not_urgent` reach the Inbox.
    #[test]
    fn an_old_ask_raised_reads_and_the_new_fields_reach_the_inbox() {
        let old: AskRaised = serde_json::from_str(r#"{"question":"q","options":["a"]}"#).unwrap();
        assert!(old.note_options.is_empty() && !old.not_urgent);
        let out = serde_json::to_value(&old).unwrap();
        assert!(out.get("note_options").is_none() && out.get("not_urgent").is_none());
        let new: AskRaised = serde_json::from_str(
            r#"{"question":"q","options":["a","Other"],"note_options":["Other"],"not_urgent":true}"#,
        )
        .unwrap();
        let mut s = State::default();
        s.apply(&role("agent:h/s/a", Level::DomainLead));
        let e = agent_ev(Known::AskRaised(new));
        let id = e.id.clone();
        s.apply(&e.into_event());
        let i = s.inbox().into_iter().find(|i| i.id == id).unwrap();
        assert_eq!(i.ask.note_options, vec!["Other".to_string()]);
        assert!(i.ask.not_urgent);
    }

    /// #2881: the button that sends a card back to the lead stands only where a chat may answer
    /// too. A merge approval (where "decide this yourself" would read as a yes), an unknown rule
    /// ("weakening a guard" is written that way) and none have none, nor has a host.
    #[test]
    fn only_a_card_a_chat_may_close_is_sent_back() {
        use crate::state::tests::up_ev;
        let offered = |by: &str, rule: Option<&str>| {
            let mut a = raised("q?");
            a.rule = rule.map(str::to_string);
            let mut s = State::default();
            s.apply(&role("agent:h/s/a", Level::DomainLead));
            s.apply(&up_ev("agent:h/s/a"));
            let mut e = agent_ev(Known::AskRaised(a));
            e.actor.id = by.into();
            let e = e.into_event();
            s.apply(&e);
            let item = s.inbox().into_iter().find(|i| i.id == e.id).unwrap();
            item.send_back
        };
        let a = "agent:h/s/a";
        assert_eq!(
            offered(a, Some("my lead cannot decide this")).as_deref(),
            Some(a)
        );
        assert!(offered(a, Some(" Product Choice ")).is_some());
        assert!(offered(a, Some("merge approval")).is_none());
        assert!(offered(a, Some(" Merge Approval ")).is_none());
        assert!(offered(a, Some("weakening a guard")).is_none());
        assert!(offered(a, None).is_none());
        assert!(offered(a, Some("money")).is_none());
        assert!(offered("host:h", Some("product choice")).is_none());
        // An implementer's lead decides, so the button names it.
        let (lead, worker) = ("agent:h/s/lead", "agent:h/s/impl");
        let mut s = State::default();
        s.apply(&role(worker, Level::Implementer));
        s.apply(&up_ev(lead));
        s.roles.get_mut(worker).unwrap().lead = Some(lead.into());
        let mut a = raised("q?");
        a.rule = Some("product choice".into());
        let mut e = agent_ev(Known::AskRaised(a));
        e.actor.id = worker.into();
        s.apply(&e.into_event());
        assert_eq!(s.inbox()[0].send_back.as_deref(), Some(lead));
    }

    /// #1252: a card names the lead who runs the work: the ask's `lead`, else its `reference`
    /// task's lead; an old ask names none; the old shape reads and is what is written.
    #[test]
    fn an_inbox_card_names_the_lead_of_its_work() {
        let old: AskRaised = serde_json::from_str(r#"{"question":"q"}"#).unwrap();
        assert!(old.lead.is_none() && old.reference.is_none());
        let out = serde_json::to_value(&old).unwrap();
        assert!(out.get("lead").is_none() && out.get("reference").is_none());
        let mut s = State::default();
        s.apply(&role("agent:h/s/a", Level::RootCoordinator));
        let t0 = chrono::Utc::now();
        let mut work =
            crate::state::task_for_test("r", "Fix the login", TaskState::Working, None, t0);
        work.lead = Some("agent:h/s/lead-1".into());
        work.url = Some("https://github.com/o/r/issues/7".into());
        s.tasks.insert(crate::state::task_id("o/r", 7), work);
        let raise = |s: &mut State, r: AskRaised| {
            let e = agent_ev(Known::AskRaised(r));
            let id = e.id.clone();
            s.apply(&e.into_event());
            id
        };
        let none = raise(&mut s, raised("no lead"));
        let mut by_ref = raised("by reference");
        by_ref.reference = Some("o/r#7".into());
        let by_ref = raise(&mut s, by_ref);
        let mut named = raised("named");
        named.lead = Some("agent:h/s/other".into());
        let named = raise(&mut s, named);
        let lead = |s: &State, id: &str| s.inbox().into_iter().find(|i| i.id == id).unwrap().lead;
        assert_eq!(lead(&s, &none), None, "lead not named");
        let l = lead(&s, &by_ref).unwrap();
        assert_eq!(l.agent, "agent:h/s/lead-1");
        assert_eq!(l.title.as_deref(), Some("Fix the login"));
        assert_eq!(l.url.as_deref(), Some("https://github.com/o/r/issues/7"));
        assert_eq!(lead(&s, &named).unwrap().agent, "agent:h/s/other");
    }

    /// #1252: a reference to a PR (no task of that number) keeps the named lead and still
    /// links; with no lead named either, the card names none.
    #[test]
    fn a_reference_with_no_task_links_and_names_only_a_named_lead() {
        let mut s = State::default();
        s.apply(&role("agent:h/s/a", Level::RootCoordinator));
        for lead in [None, Some("agent:h/s/lead")] {
            let mut r = raised("q");
            r.reference = Some("o/r#9".into());
            r.lead = lead.map(str::to_string);
            let e = agent_ev(Known::AskRaised(r));
            let id = e.id.clone();
            s.apply(&e.into_event());
            let got = s.inbox().into_iter().find(|i| i.id == id).unwrap().lead;
            assert_eq!(got.as_ref().map(|l| l.agent.as_str()), lead);
            if let Some(l) = got {
                assert_eq!(l.title, None);
                assert_eq!(l.url.as_deref(), Some("https://github.com/o/r/issues/9"));
            }
        }
    }

    /// #1252: a card follows its lead through a handoff that names the replaced spawn (#640),
    /// a second handoff and a rename, and still does once the replaced leads are gone and
    /// their spawn records pruned.
    #[test]
    fn a_cards_lead_follows_handoffs_and_a_rename_past_the_spawn_records() {
        use crate::state::tests::{spawn_req_ev, spawn_result_ev, up_ev};
        let (l1, l2, l3) = ("agent:h/s/lead-1", "agent:h/s/lead-2", "agent:h/s/lead-3");
        let mut s = State::default();
        s.apply(&role("agent:h/s/a", Level::RootCoordinator));
        let mut r = raised("q");
        r.lead = Some(l1.into());
        s.apply(&agent_ev(Known::AskRaised(r)).into_event());
        let lead = |s: &State| s.inbox()[0].lead.clone().unwrap().agent;
        let start = |s: &mut State, agent: &str, replaces: Option<&str>, ok: bool| {
            let req = spawn_req_ev(agent, replaces);
            s.apply(&req);
            s.apply(&spawn_result_ev(&req, agent, ok, None));
            req.id
        };
        let first = start(&mut s, l1, None, true);
        // A handoff that failed moves nothing.
        start(&mut s, "agent:h/s/lead-x", Some(&first), false);
        assert_eq!(lead(&s), l1);
        let second = start(&mut s, l2, Some(&first), true);
        assert_eq!(lead(&s), l2);
        start(&mut s, l3, Some(&second), true);
        assert_eq!(lead(&s), l3);
        s.apply(&up_ev(l3));
        // Two days on, nothing but the successor is left of the chain.
        let mut late = ev(ActorKind::Agent, Known::AskRaised(raised("later")))
            .task("task:p/1")
            .into_event();
        late.ts += chrono::Duration::days(2);
        s.apply(&late);
        assert!(!s.spawns.contains_key(&first) && !s.spawns.contains_key(&second));
        let first_card = |s: &State| {
            let i = s.inbox().into_iter().find(|i| i.ask.question == "q");
            i.unwrap().lead.unwrap().agent
        };
        assert_eq!(first_card(&s), l3);
        s.rename(l3, "agent:h/s/lead").unwrap();
        assert_eq!(first_card(&s), "agent:h/s/lead");
        // The first id is spawned again: it is its own agent, not a replaced one.
        s.apply(&spawn_req_ev(l1, None));
        assert_eq!(s.running_now(l1), l1);
    }

    /// #1252: what `ask` fills in, by who asks.
    #[test]
    fn an_ask_defaults_to_the_callers_lead_and_its_tasks_issue() {
        let (root, lead, worker) = ("agent:h/s/root", "agent:h/s/lead", "agent:h/s/w");
        let mut s = State::default();
        s.apply(&role(root, Level::RootCoordinator));
        s.apply(&role_led(lead, Level::DomainLead, Some(root)));
        s.apply(&role_led(worker, Level::Implementer, Some(lead)));
        let t0 = chrono::Utc::now();
        let mut work = crate::state::task_for_test("r", "t", TaskState::Working, None, t0);
        work.url = Some("https://github.com/o/r/issues/7".into());
        s.tasks.insert("task:r/7".into(), work.clone());
        work.lead = Some("agent:h/s/other".into());
        s.tasks.insert("task:r/8".into(), work);
        let names = |me: &str, task: &str, l: Option<&str>, r: Option<&str>| {
            let (lead, reference, fallback) =
                s.ask_names(me, task, l.map(str::to_string), r.map(str::to_string));
            assert_eq!(fallback, me == root && task == "task:r/7", "{me} {task}");
            (lead, reference)
        };
        let own = |l: Option<&str>, r: &str| (l.map(str::to_string), Some(r.to_string()));
        assert_eq!(
            names(worker, "task:r/7", None, None),
            own(Some(lead), "o/r#7")
        );
        // A lead runs its own work; its lead, the root, only asks for it.
        assert_eq!(
            names(lead, "task:r/7", None, None),
            own(Some(lead), "o/r#7")
        );
        // The root asks for somebody else: the task's lead, or with none itself.
        assert_eq!(
            names(root, "task:r/8", None, None),
            own(Some("agent:h/s/other"), "o/r#8")
        );
        assert_eq!(
            names(root, "task:r/7", None, None),
            own(Some(root), "o/r#7")
        );
        // Only a reference: the reader takes its task's lead from the log.
        assert_eq!(
            names(worker, "task:r/7", None, Some("o/r#8")),
            own(None, "o/r#8")
        );
        // As given.
        assert_eq!(
            names(worker, "task:r/7", Some("agent:h/s/x"), Some("o/q#1")),
            own(Some("agent:h/s/x"), "o/q#1")
        );
        // A task with no issue has no reference.
        assert_eq!(
            names(worker, "task:r/slug", None, None),
            (Some(lead.into()), None)
        );
    }

    /// #1252: the root owns the tasks it asks other agents' questions on. As their owner it is
    /// no lead, there or through `--ref`: it is named only as the fallback, which is reported.
    #[test]
    fn the_root_asking_on_a_task_it_owns_is_the_reported_fallback() {
        let (root, worker) = ("agent:h/s/root", "agent:h/s/w");
        let mut s = State::default();
        s.apply(&role(root, Level::RootCoordinator));
        let t0 = chrono::Utc::now();
        let mut task = |id: &str, owner: &str| {
            let owner = Some(owner.to_string());
            let t = crate::state::task_for_test("p", "t", TaskState::Working, owner, t0);
            s.tasks.insert(id.into(), t);
        };
        task("task:decisions/x", root);
        task("task:r/7", root);
        task("task:r/8", worker);
        let on = "task:decisions/x";
        assert_eq!(
            s.ask_names(root, on, None, None),
            (Some(root.into()), None, true)
        );
        let by_ref = |r: &str| s.ask_names(root, on, None, Some(r.into()));
        assert_eq!(
            by_ref("o/r#7"),
            (Some(root.into()), Some("o/r#7".into()), true)
        );
        // Another agent that owns the work is its lead: the reader takes it from the task.
        assert_eq!(by_ref("o/r#8"), (None, Some("o/r#8".into()), false));
        assert_eq!(s.reference_lead(Some("o/r#8")).as_deref(), Some(worker));
    }

    /// #1239 item 4: an ask on a task another open task waits on, or a host's escalation,
    /// blocks work and comes first; then oldest; not urgent after; answered last.
    #[test]
    fn the_inbox_order_puts_what_blocks_work_first() {
        let mut s = State::default();
        s.apply(&role("agent:h/s/a", Level::DomainLead));
        let t0 = chrono::Utc::now();
        let mut waiting = crate::state::task_for_test("p", "w", TaskState::Working, None, t0);
        waiting.blocked_by.insert("task:p/blocker".into());
        s.tasks.insert("task:p/waits".into(), waiting);
        let mut ids = vec![];
        for (n, (task, q, later)) in [
            ("task:p/old", "old", false),
            ("task:p/blocker", "blocks", false),
            ("task:p/mid", "mid", false),
            ("task:p/later", "later", true),
        ]
        .into_iter()
        .enumerate()
        {
            let mut r = raised(q);
            r.not_urgent = later;
            let mut e = ev(ActorKind::Agent, Known::AskRaised(r)).task(task);
            e.ts = t0 + chrono::Duration::seconds(n as i64);
            ids.push(e.id.clone());
            s.apply(&e.into_event());
        }
        let order: Vec<String> = s
            .inbox_ordered()
            .into_iter()
            .map(|i| i.ask.question)
            .collect();
        assert_eq!(order, ["blocks", "old", "mid", "later"]);
        let blocker = s.inbox().into_iter().find(|i| i.id == ids[1]).unwrap();
        assert!(blocker.blocks);
        // Once the waiting task finishes, nothing waits on the blocker any more.
        let done = crate::state::task_for_test("p", "w", TaskState::Completed, None, t0);
        let mut done = done;
        done.blocked_by.insert("task:p/blocker".into());
        s.tasks.insert("task:p/waits".into(), done);
        assert!(
            !s.inbox()
                .into_iter()
                .find(|i| i.id == ids[1])
                .unwrap()
                .blocks
        );
    }

    #[test]
    fn blockers_asks_msgs_open_and_close() {
        let mut s = State::default();
        let b = agent_ev(Known::BlockerRaised(BlockerRaised {
            agent: None,
            what: "sim".into(),
            owner: None,
            unblocks_when: None,
            wake_at: None,
            pid: None,
            started: None,
        }));
        let bid = b.id.clone();
        s.apply(&b.into_event());
        let ask = agent_ev(Known::AskRaised(AskRaised {
            goal_yes: None,
            addressee: None,
            passes: vec![],
            merge_yes: None,
            builds: None,
            note_options: vec![],
            not_urgent: false,
            rule: None,
            why: None,
            lead: None,
            reference: None,
            question: "a or b?".into(),
            options: vec!["a".into(), "b".into()],
            recommendation: Some("a".into()),
            context: None,
            cause: None,
        }));
        s.apply(&ask.into_event());
        let m = ev(
            ActorKind::Agent,
            Known::MsgSent(MsgSent {
                to: "agent:h/s/b".into(),
                kind: "FYI".into(),
                reference: "task:p/1".into(),
                text: "hi".into(),
                closes: Vec::new(),
                group: None,
                answer_by: None,
            }),
        );
        let mid = m.id.clone();
        s.apply(&m.into_event());
        assert_eq!((s.blockers.len(), s.asks.len(), s.msgs().len()), (1, 1, 1));

        s.apply(
            &ev(
                ActorKind::Agent,
                Known::BlockerResolved(BlockerResolved { note: None }),
            )
            .re(&bid)
            .into_event(),
        );
        s.apply(
            &ev(
                ActorKind::Host,
                Known::MsgDelivered(MsgDelivered {
                    to: "agent:h/s/b".into(),
                    observed: AgentState::Working,
                    rung: None,
                    attempts: None,
                    ack: false,
                    session: None,
                    taken: false,
                }),
            )
            .re(&mid)
            .into_event(),
        );
        assert_eq!((s.blockers.len(), s.msgs().len()), (0, 0));
    }

    /// #3114: each side of "long over", by one card's fields.
    #[test]
    fn an_answered_card_is_long_over_ten_minutes_after_its_taking_and_its_undo_time() {
        let mut s = State::default();
        s.apply(&role("agent:h/s/dl", Level::DomainLead));
        let ask = ask_by("agent:h/s/dl", "which?");
        s.apply(&ask);
        let mut card = s.inbox().remove(0);
        let at = |secs: i64| ask.ts + chrono::Duration::seconds(secs);
        assert!(
            !card.is_long_over(at(400 * 86_400)),
            "an open card, whatever its age"
        );

        let answered = Answered {
            ask: card.ask.clone(),
            answer: "a".into(),
            approve: false,
            approves: None,
            msg: "m".into(),
            at: at(0),
            acked: None,
            hold: None,
            avoidable: None,
            by: None,
            rule: None,
            why: None,
            event: None,
            claimed_at: None,
            claimed_words: None,
            claimed_to: vec![],
        };
        card.answer = Some(answered.clone());
        assert!(!card.is_long_over(at(86_400)), "not taken");

        // Taken during the Undo time: its end counts, then the taking where that is later.
        for (acked, over) in [(1, 5 + 600), (60, 60 + 600)] {
            card.answer.as_mut().unwrap().acked = Some(at(acked));
            assert!(!card.is_long_over(at(over - 1)), "{acked}");
            assert!(card.is_long_over(at(over)), "{acked}");
        }
        // A held answer has its own end.
        let taken = card.answer.as_mut().unwrap();
        taken.acked = Some(at(1));
        taken.hold = Some(AnswerHold {
            held: "h".into(),
            press: "p".into(),
            until: at(30),
        });
        assert!(!card.is_long_over(at(629)));
        assert!(card.is_long_over(at(630)));

        let long = at(86_400);
        let mut merge = card.clone();
        merge.ask.rule = Some("merge approval".into());
        assert!(is_merge_approval(merge.ask.rule.as_deref()));
        assert!(merge.is_long_over(long), "a merge card");

        let mut changing = card.clone();
        changing.pending = Some(PendingAnswer {
            answer: "b".into(),
            approve: false,
            held: "h2".into(),
            until: at(5),
            by: "human:board".into(),
            at: at(0),
            avoidable: None,
        });
        assert!(!changing.is_long_over(long), "a change is pending");

        let mut trees = card.clone();
        trees.ask.cause = Some("ownerless@h/before-fleet".into());
        assert!(trees.is_long_over(long), "answered with its option");
        trees.answer.as_mut().unwrap().answer = "not yet".into();
        assert!(
            !trees.is_long_over(long),
            "own words: it can still be changed"
        );
    }

    fn ask_by(agent: &str, q: &str) -> Event {
        let mut e = ev(
            ActorKind::Agent,
            Known::AskRaised(AskRaised {
                goal_yes: None,
                addressee: None,
                passes: vec![],
                merge_yes: None,
                builds: None,
                note_options: vec![],
                not_urgent: false,
                rule: None,
                why: None,
                lead: None,
                reference: None,
                question: q.into(),
                options: vec!["a".into(), "b".into(), "c".into()],
                recommendation: None,
                context: None,
                cause: None,
            }),
        )
        .task("task:p/1");
        e.actor.id = agent.into();
        e.into_event()
    }

    #[test]
    fn the_inbox_holds_every_asker_with_a_role() {
        let mut s = State::default();
        for (agent, level) in [
            ("agent:h/s/impl", Level::Implementer),
            ("agent:h/s/il", Level::ImplementationLead),
            ("agent:h/s/dl", Level::DomainLead),
            ("agent:h/s/rc", Level::RootCoordinator),
        ] {
            s.apply(&role(agent, level));
            s.apply(&ask_by(agent, agent));
        }
        assert_eq!(s.inbox().len(), 4, "an implementer's ask is in");
    }

    /// #2714: the question of an asker with no role is the coordinator's, who is rung for it;
    /// with none up it is the operator's, in the list and in its number alike.
    #[test]
    fn a_roleless_askers_question_is_the_coordinators_and_never_nobodys() {
        let (rc, norole) = ("agent:h/s/rc", "agent:h/s/norole");
        let mut s = State::default();
        s.apply(&role(rc, Level::RootCoordinator));
        let ask = ask_by(norole, "which one?");
        s.apply(&ask);
        let open = |s: &State| {
            let listed = s.inbox().into_iter().filter(|i| i.answer.is_none()).count();
            assert_eq!(listed, s.waits_for_operator());
            listed
        };
        assert_eq!(open(&s), 1, "no coordinator is up");
        let up = serde_json::json!({"id": crate::event::new_id(), "v": 1, "ts": ask.ts,
            "actor": {"kind": "host", "id": "host:h"}, "project": "p", "type": "agent.up",
            "data": {"agent": rc, "host": "h", "state": "idle"}});
        s.apply(&serde_json::from_value(up).unwrap());
        assert_eq!(open(&s), 0);
        let asked = s.asks[&ask.id].ask();
        assert_eq!(s.answerer(asked).as_deref(), Some(rc));
        assert!(s.may_answer(rc, asked));
        let min = chrono::Duration::minutes(10);
        let rung = s.asks_to_ring("agent:h/s/", ask.ts + min, min);
        assert_eq!(rung.len(), 1);
        assert_eq!(rung[0].1, rc);
    }

    #[test]
    fn a_withdrawn_ask_leaves_the_open_asks_and_is_kept_with_its_reason() {
        let mut s = State::default();
        let ask = ask_by("agent:h/s/dl", "ship it?");
        let aid = ask.id.clone();
        s.apply(&ask);
        let mut w = ev(
            ActorKind::Agent,
            Known::AskWithdrawn(AskWithdrawn {
                answer: None,
                reason: "merged already".into(),
                standing: None,
                quoted: None,
            }),
        )
        .re(&aid);
        w.actor.id = "agent:h/s/dl".into();
        s.apply(&w.into_event());
        assert!(s.asks[&aid].open().is_none(), "gone from the open asks");
        let w = s.asks[&aid].withdrawal().unwrap();
        assert_eq!(w.reason, "merged already");
        assert_eq!(w.by, "agent:h/s/dl");
        assert_eq!(w.ask.question, "ship it?", "the ask itself is kept");

        // A withdrawn ask prunes like an answered one: 24 h after it was written.
        let mut late = ask_by("agent:h/s/dl", "later");
        late.ts = w.at + ANSWER_KEPT + chrono::Duration::seconds(1);
        s.apply(&late);
        assert!(!s.asks.contains_key(&aid));
    }

    #[test]
    fn may_withdraw_is_the_asker_its_lead_chain_or_the_root() {
        let mut s = State::default();
        s.apply(&role("agent:h/s/root", Level::RootCoordinator));
        s.apply(&role_led(
            "agent:h/s/lead",
            Level::DomainLead,
            Some("agent:h/s/root"),
        ));
        s.apply(&role_led(
            "agent:h/s/worker",
            Level::Implementer,
            Some("agent:h/s/lead"),
        ));
        let ask = ask_by("agent:h/s/worker", "ship it?");
        s.apply(&ask);
        let a = s.asks[&ask.id].ask();
        assert!(s.may_withdraw("agent:h/s/worker", a), "the asker");
        assert!(s.may_withdraw("agent:h/s/lead", a), "its lead");
        assert!(s.may_withdraw("agent:h/s/root", a), "the root");
        assert!(!s.may_withdraw("agent:h/s/other", a), "a stranger");
        assert!(!s.may_withdraw("agent:h/s/lead2", a), "off the chain");
    }

    #[test]
    fn an_answer_is_sent_then_acked_and_leaves_the_open_asks() {
        let mut s = State::default();
        s.apply(&role("agent:h/s/dl", Level::DomainLead));
        let ask = ask_by("agent:h/s/dl", "ship it?");
        let aid = ask.id.clone();
        s.apply(&ask);
        let mut msg = ev(
            ActorKind::Human,
            Known::MsgSent(MsgSent {
                to: "agent:h/s/dl".into(),
                kind: "ANSWER".into(),
                reference: aid.clone(),
                text: "b".into(),
                closes: Vec::new(),
                group: None,
                answer_by: None,
            }),
        );
        msg.actor.id = "human:board".into();
        let mid = msg.id.clone();
        s.apply(&msg.into_event());
        let mut ans = ev(
            ActorKind::Human,
            Known::AskAnswered(AskAnswered {
                said: None,
                rule: None,
                why: None,
                avoidable: None,
                answer: "b".into(),
                approve: false,
                approves: None,
                msg: mid.clone(),
            }),
        )
        .re(&aid);
        ans.actor.id = "human:board".into();
        s.apply(&ans.into_event());
        assert!(
            s.asks[&aid].answered().is_some(),
            "an answered ask is no longer open"
        );
        let item = &s.inbox()[0];
        assert_eq!(item.answer.as_ref().map(|a| a.answer.as_str()), Some("b"));
        assert_eq!(item.answer.as_ref().and_then(|a| a.acked), None, "sent");

        s.apply(
            &ev(
                ActorKind::Host,
                Known::MsgDelivered(MsgDelivered {
                    to: "agent:h/s/dl".into(),
                    observed: AgentState::Working,
                    rung: None,
                    attempts: None,
                    ack: false,
                    session: None,
                    taken: false,
                }),
            )
            .re(&mid)
            .into_event(),
        );
        assert!(
            s.inbox()[0].answer.as_ref().unwrap().acked.is_some(),
            "acked"
        );
    }

    #[test]
    fn an_answer_read_before_any_ring_is_acked() {
        let mut s = State::default();
        s.apply(&role("agent:h/s/dl", Level::DomainLead));
        let ask = ask_by("agent:h/s/dl", "ship it?");
        let aid = ask.id.clone();
        s.apply(&ask);
        let mut msg = ev(
            ActorKind::Human,
            Known::MsgSent(MsgSent {
                to: "agent:h/s/dl".into(),
                kind: "ANSWER".into(),
                reference: aid.clone(),
                text: "b".into(),
                closes: Vec::new(),
                group: None,
                answer_by: None,
            }),
        );
        msg.actor.id = crate::event::BOARD_ACTOR.into();
        let mid = msg.id.clone();
        s.apply(&msg.into_event());
        let mut ans = ev(
            ActorKind::Human,
            Known::AskAnswered(AskAnswered {
                said: None,
                rule: None,
                why: None,
                avoidable: None,
                answer: "b".into(),
                approve: false,
                approves: None,
                msg: mid.clone(),
            }),
        )
        .re(&aid);
        ans.actor.id = crate::event::BOARD_ACTOR.into();
        s.apply(&ans.into_event());
        let read = |by: &str| {
            let mut e = ev(ActorKind::Agent, Known::MsgRead(MsgRead {})).re(&mid);
            e.actor.id = by.into();
            e.into_event()
        };
        s.apply(&read("agent:h/s/other"));
        let acked = |s: &State| s.asks[&aid].answered().unwrap().acked;
        assert_eq!(acked(&s), None, "only the asker's read counts");
        s.apply(&read("agent:h/s/dl"));
        assert!(acked(&s).is_some());
    }

    #[test]
    fn the_ask_table_replaces_an_answer_and_refuses_late_moves() {
        let mut s = State::default();
        let ask = ask_by("agent:h/s/dl", "ship it?");
        let aid = ask.id.clone();
        s.apply(&ask);
        let answered = |re: &str, answer: &str, msg: &str| {
            ev(
                ActorKind::Human,
                Known::AskAnswered(AskAnswered {
                    said: None,
                    rule: None,
                    why: None,
                    avoidable: None,
                    answer: answer.into(),
                    approve: false,
                    approves: None,
                    msg: msg.into(),
                }),
            )
            .re(re)
            .into_event()
        };
        let delivered = |re: &str| {
            ev(
                ActorKind::Host,
                Known::MsgDelivered(MsgDelivered {
                    to: "agent:h/s/dl".into(),
                    observed: AgentState::Working,
                    rung: None,
                    attempts: None,
                    ack: false,
                    session: None,
                    taken: false,
                }),
            )
            .re(re)
            .into_event()
        };
        s.apply(&answered(&aid, "b", "m1"));
        s.apply(&delivered("m1"));
        assert!(s.asks[&aid].answered().unwrap().acked.is_some());
        // A second answer replaces the first: its text and tell, back to un-acked.
        s.apply(&answered(&aid, "c", "m2"));
        let an = s.asks[&aid].answered().unwrap().clone();
        assert_eq!((an.answer.as_str(), an.msg.as_str()), ("c", "m2"));
        assert_eq!(an.acked, None, "the new answer waits for its tell's ack");
        // A delivered of the replaced tell, a late withdrawal and one of another tell move nothing.
        s.apply(&delivered("m1"));
        s.apply(
            &ev(
                ActorKind::Agent,
                Known::AskWithdrawn(AskWithdrawn {
                    answer: None,
                    reason: "x".into(),
                    standing: None,
                    quoted: None,
                }),
            )
            .re(&aid)
            .into_event(),
        );
        s.apply(&delivered("m-other"));
        assert_eq!(s.asks[&aid].answered(), Some(&an));
        // The new tell acks it once; a second delivered does not move the time.
        s.apply(&delivered("m2"));
        let first = s.asks[&aid].answered().unwrap().acked.unwrap();
        let mut later = delivered("m2");
        later.ts = first + chrono::Duration::seconds(1);
        s.apply(&later);
        assert_eq!(s.asks[&aid].answered().unwrap().acked, Some(first));
        // A withdrawn ask refuses everything too.
        let ask2 = ask_by("agent:h/s/dl", "another?");
        s.apply(&ask2);
        s.apply(
            &ev(
                ActorKind::Agent,
                Known::AskWithdrawn(AskWithdrawn {
                    answer: None,
                    reason: "x".into(),
                    standing: None,
                    quoted: None,
                }),
            )
            .re(&ask2.id)
            .into_event(),
        );
        s.apply(&answered(&ask2.id, "b", "m3"));
        assert!(s.asks[&ask2.id].withdrawal().is_some());
    }

    #[test]
    fn asks_answers_and_withdrawn_keep_their_wire_maps() {
        let old = serde_json::json!({
            "asks": {"a1": {"project": "", "task": null, "by": "agent:h/s/a", "question": "q?",
                            "options": [], "recommendation": null, "context": null,
                            "since": "2026-01-01T00:00:00Z"}},
            "answers": {"a2": {"ask": {"project": "", "task": null, "by": "agent:h/s/a",
                                       "question": "q2?", "options": [], "recommendation": null,
                                       "context": null, "since": "2026-01-01T00:00:00Z"},
                               "answer": "yes", "approve": true, "approves": "q2?", "msg": "m1",
                               "at": "2026-01-01T00:01:00Z", "acked": "2026-01-01T00:02:00Z"}},
            "withdrawn": {"a3": {"ask": {"project": "", "task": null, "by": "agent:h/s/a",
                                         "question": "q3?", "options": [], "recommendation": null,
                                         "context": null, "since": "2026-01-01T00:00:00Z"},
                                 "reason": "moot", "by": "agent:h/s/a",
                                 "at": "2026-01-01T00:03:00Z"}},
        });
        #[derive(Serialize, Deserialize)]
        struct Holder {
            #[serde(flatten, with = "crate::state::ask_wire")]
            asks: BTreeMap<String, AskState>,
        }
        let h: Holder = serde_json::from_value(old.clone()).unwrap();
        assert!(h.asks["a1"].open().is_some());
        assert!(h.asks["a2"].answered().unwrap().approve);
        assert_eq!(h.asks["a3"].withdrawal().unwrap().reason, "moot");
        assert_eq!(serde_json::to_value(&h).unwrap(), old);
    }

    /// #1269: every state against every input; a pair the legal list lacks is refused.
    #[test]
    fn the_ask_table_allows_only_the_listed_moves() {
        let t0 = chrono::Utc::now();
        let until = t0 + chrono::Duration::seconds(10);
        let late = until;
        let raised = ask_by("agent:h/s/dl", "q?");
        let mut s = State::default();
        s.apply(&raised);
        let open = s.asks[&raised.id].clone();
        let ask = open.ask().clone();
        let given = |answer: &str, msg: &str, hold: Option<AnswerHold>| Answered {
            event: None,
            claimed_at: None,
            claimed_words: None,
            claimed_to: Vec::new(),
            rule: None,
            why: None,
            by: None,
            avoidable: None,
            ask: ask.clone(),
            answer: answer.into(),
            approve: false,
            approves: None,
            msg: msg.into(),
            at: t0,
            acked: None,
            hold,
        };
        let hold = |held: &str| AnswerHold {
            held: held.into(),
            press: "p".into(),
            until,
        };
        let pend = |held: &str, answer: &str, prior: Option<Answered>| {
            AskState::Pending(Pending {
                avoidable: None,
                ask: ask.clone(),
                hold: hold(held),
                answer: answer.into(),
                approve: false,
                replaces: prior.as_ref().map(|a| a.answer.clone()),
                by: "human:board".into(),
                at: t0,
                prior: prior.map(Box::new),
            })
        };
        let acked = |a: Answered| Answered {
            acked: Some(t0),
            ..a
        };
        let old = given("old", "m-old", None);
        let withdrawn = AskState::Withdrawn(Withdrawn {
            answer: None,
            ask: ask.clone(),
            reason: "r".into(),
            by: "agent:h/s/dl".into(),
            at: t0,
        });
        let for_lead = Ask {
            addressee: Some("agent:h/s/dl".into()),
            ..ask.clone()
        };
        let passed = AskState::Passed(Passed {
            ask: for_lead.clone(),
            card: "c1".into(),
        });
        let states = [
            ("for-lead", AskState::Open(for_lead.clone())),
            ("passed", passed.clone()),
            ("open", open.clone()),
            ("pending", pend("h1", "b", None)),
            ("change", pend("h1", "b", Some(old.clone()))),
            ("answered", AskState::Answered(old.clone())),
            ("withdrawn", withdrawn.clone()),
        ];

        let held = |replaces: Option<&str>| AnswerHeld {
            avoidable: None,
            answer: "c".into(),
            approve: false,
            replaces: replaces.map(str::to_string),
            press: "p".into(),
            until,
        };
        let answered = |answer: &str| AskAnswered {
            said: None,
            rule: None,
            why: None,
            avoidable: None,
            answer: answer.into(),
            approve: false,
            approves: None,
            msg: "m-new".into(),
        };
        let (first, change, stale) = (held(None), held(Some("old")), held(Some("other")));
        let (same, other) = (answered("b"), answered("z"));
        let press = |d| AskMove::Held {
            held: "h2",
            d,
            by: "human:board",
            at: t0,
        };
        let undo = |held, at| AskMove::Undone { held, at };
        let agent_send = |d| AskMove::Answered {
            d,
            agent: Some("agent:h/s/dl"),
            at: t0,
        };
        let approval = AskAnswered {
            approve: true,
            ..answered("b")
        };
        let moves = [
            ("pass", AskMove::Passed { card: "c1" }),
            ("return", AskMove::Returned { card: "c1" }),
            ("return-other", AskMove::Returned { card: "c0" }),
            ("agent-send", agent_send(&same)),
            ("agent-approve", agent_send(&approval)),
            ("press", press(&first)),
            ("press-change", press(&change)),
            ("press-stale", press(&stale)),
            ("undo", undo("h1", t0)),
            ("undo-late", undo("h1", late)),
            ("undo-other", undo("h0", t0)),
            (
                "send",
                AskMove::Answered {
                    d: &same,
                    agent: None,
                    at: t0,
                },
            ),
            (
                "send-other",
                AskMove::Answered {
                    d: &other,
                    agent: None,
                    at: t0,
                },
            ),
            (
                "withdraw",
                AskMove::Withdrawn {
                    answer: None,
                    reason: "r",
                    by: "agent:h/s/dl",
                    at: t0,
                },
            ),
            (
                "ack-old",
                AskMove::Delivered {
                    msg: "m-old",
                    at: t0,
                },
            ),
            (
                "ack-new",
                AskMove::Delivered {
                    msg: "m-new",
                    at: t0,
                },
            ),
        ];

        let sent = |answer: &str, hold| AskState::Answered(given(answer, "m-new", hold));
        let of_lead = |a: Answered| Answered {
            ask: for_lead.clone(),
            ..a
        };
        let withdrawn_lead = AskState::Withdrawn(Withdrawn {
            answer: None,
            ask: for_lead.clone(),
            reason: "r".into(),
            by: "agent:h/s/dl".into(),
            at: t0,
        });
        let pend_lead = |answer: &str| match pend("h2", answer, None) {
            AskState::Pending(p) => AskState::Pending(Pending {
                ask: for_lead.clone(),
                ..p
            }),
            other => other,
        };
        let sent_lead = |answer: &str| AskState::Answered(of_lead(given(answer, "m-new", None)));
        let by_agent = AskState::Answered(Answered {
            by: Some("agent:h/s/dl".into()),
            ..of_lead(given("b", "m-new", None))
        });
        let legal = [
            (("for-lead", "pass"), passed.clone()),
            (("for-lead", "agent-send"), by_agent),
            // A person answers it too.
            (("for-lead", "press"), pend_lead("c")),
            (("for-lead", "press-change"), pend_lead("c")),
            (("for-lead", "press-stale"), pend_lead("c")),
            (("for-lead", "send"), sent_lead("b")),
            (("for-lead", "send-other"), sent_lead("z")),
            (("for-lead", "withdraw"), withdrawn_lead.clone()),
            // Passed on, it is the operator's: no agent answers it.
            (("passed", "return"), AskState::Open(for_lead.clone())),
            (("passed", "send"), sent_lead("b")),
            (("passed", "send-other"), sent_lead("z")),
            (("passed", "withdraw"), withdrawn_lead),
            // A press names what it replaces only on a change; on an open ask it is ignored.
            (("open", "press"), pend("h2", "c", None)),
            (("open", "press-change"), pend("h2", "c", None)),
            (("open", "press-stale"), pend("h2", "c", None)),
            (("open", "send"), sent("b", None)),
            (("open", "send-other"), sent("z", None)),
            (("open", "withdraw"), withdrawn.clone()),
            (("pending", "undo"), open.clone()),
            (("pending", "send"), sent("b", Some(hold("h1")))),
            (("pending", "withdraw"), withdrawn.clone()),
            (("change", "undo"), AskState::Answered(old.clone())),
            (("change", "send"), sent("b", Some(hold("h1")))),
            (("change", "withdraw"), withdrawn.clone()),
            (
                ("change", "ack-old"),
                pend("h1", "b", Some(acked(old.clone()))),
            ),
            (
                ("answered", "press-change"),
                pend("h2", "c", Some(old.clone())),
            ),
            (("answered", "send"), sent("b", None)),
            (("answered", "send-other"), sent("z", None)),
            (("answered", "ack-old"), AskState::Answered(acked(old))),
        ];
        let mut seen = 0;
        for (sn, state) in &states {
            for (mn, mv) in &moves {
                let want = legal.iter().find(|(k, _)| *k == (*sn, *mn)).map(|(_, w)| {
                    seen += 1;
                    // The press itself is kept as the event said, whatever the ask held.
                    match (w, mv) {
                        (AskState::Pending(p), AskMove::Held { d, .. }) => {
                            AskState::Pending(Pending {
                                replaces: d.replaces.clone(),
                                ..p.clone()
                            })
                        }
                        _ => w.clone(),
                    }
                });
                assert_eq!(state.next(mv), want, "{sn} + {mn}");
            }
        }
        assert_eq!(seen, legal.len(), "every legal pair was tried");
    }

    /// #1269: an older reader finds a pending ask where it was; a newer one reads it back whole.
    #[test]
    fn a_pending_ask_stays_in_its_old_map_and_round_trips() {
        let mut s = State::default();
        let (first, change) = (ask_by("agent:h/s/dl", "1"), ask_by("agent:h/s/dl", "2"));
        let press = |re: &str, replaces: Option<&str>| {
            ev(
                ActorKind::Human,
                Known::AnswerHeld(AnswerHeld {
                    avoidable: None,
                    answer: "b".into(),
                    approve: false,
                    replaces: replaces.map(str::to_string),
                    press: "p".into(),
                    until: chrono::Utc::now() + chrono::Duration::seconds(10),
                }),
            )
            .re(re)
            .into_event()
        };
        s.apply(&first);
        s.apply(&change);
        s.apply(
            &ev(
                ActorKind::Human,
                Known::AskAnswered(AskAnswered {
                    said: None,
                    rule: None,
                    why: None,
                    avoidable: None,
                    answer: "a".into(),
                    approve: false,
                    approves: None,
                    msg: "m".into(),
                }),
            )
            .re(&change.id)
            .into_event(),
        );
        s.apply(&press(&first.id, None));
        s.apply(&press(&change.id, Some("a")));
        let v = serde_json::to_value(&s).unwrap();
        assert_eq!(v["asks"][&first.id]["question"], "1");
        assert_eq!(v["answers"][&change.id]["answer"], "a");
        assert_eq!(v["pending"].as_object().unwrap().len(), 2);
        let back: State = serde_json::from_value(v).unwrap();
        assert_eq!(back.asks, s.asks);
        assert!(back.asks.values().all(|a| a.pending().is_some()));
        assert!(back.asks[&first.id].open().is_some(), "the asker waits on");
        assert!(back.asks[&change.id].open().is_none());
    }

    /// #1741, wire rule step 1: the events and the snapshot of before read, and nothing new is
    /// written for what they do not say: a missing tick stays missing.
    #[test]
    fn the_old_shapes_of_an_ask_read_and_write_no_new_field() {
        fn same<T: serde::de::DeserializeOwned + Serialize>(json: &str) {
            let old: T = serde_json::from_str(json).unwrap();
            let want: serde_json::Value = serde_json::from_str(json).unwrap();
            assert_eq!(serde_json::to_value(&old).unwrap(), want);
        }
        same::<AskRaised>(r#"{"question":"q"}"#);
        same::<AskAnswered>(r#"{"answer":"a","msg":"m"}"#);
        same::<AnswerHeld>(r#"{"answer":"a","press":"p","until":"2026-01-01T00:00:00Z"}"#);
        same::<AskWithdrawn>(r#"{"reason":"r"}"#);

        let mut s = State::default();
        let e = ask_by("agent:h/s/dl", "q");
        s.apply(&e);
        let v = serde_json::to_value(&s).unwrap();
        for field in ["rule", "why", "avoidable"] {
            assert!(v["asks"][&e.id].get(field).is_none(), "{field}");
        }
        let back: State = serde_json::from_value(v).unwrap();
        assert_eq!(back.asks, s.asks);
    }

    /// #1741: the rule and the reason stay on the ask, the tick on its answer, held or sent, and
    /// the chat answer on a withdrawal; all of it comes back from a snapshot.
    #[test]
    fn the_rule_the_tick_and_the_chat_answer_reach_the_state() {
        let mut s = State::default();
        s.apply(&role("agent:h/s/dl", Level::DomainLead));
        let mut ask = ask_by("agent:h/s/dl", "q");
        let chat = ask_by("agent:h/s/dl", "chat");
        if let crate::event::Body::Known(Known::AskRaised(d)) = &mut ask.body {
            d.rule = Some("merge approval".into());
            d.why = Some("A merge needs the operator.".into());
        }
        s.apply(&ask);
        s.apply(&chat);
        let human = |body: Known, re: &str| ev(ActorKind::Human, body).re(re).into_event();
        let held = |replaces: Option<&str>, answer: &str, avoidable: bool| {
            human(
                Known::AnswerHeld(AnswerHeld {
                    answer: answer.into(),
                    approve: false,
                    replaces: replaces.map(str::to_string),
                    press: answer.into(),
                    until: chrono::Utc::now() + chrono::Duration::seconds(60),
                    avoidable: Some(avoidable),
                }),
                &ask.id,
            )
        };
        let sent = |answer: &str, avoidable: bool| {
            human(
                Known::AskAnswered(AskAnswered {
                    said: None,
                    rule: None,
                    why: None,
                    answer: answer.into(),
                    approve: false,
                    approves: None,
                    msg: "m".into(),
                    avoidable: Some(avoidable),
                }),
                &ask.id,
            )
        };
        let card = |s: &State| s.inbox().into_iter().find(|i| i.id == ask.id).unwrap();

        s.apply(&held(None, "a", false));
        assert_eq!(card(&s).pending.unwrap().avoidable, Some(false));
        s.apply(&sent("a", false));
        let a = card(&s).answer.unwrap();
        assert_eq!(a.avoidable, Some(false));
        assert_eq!(a.ask.rule.as_deref(), Some("merge approval"));
        assert_eq!(a.ask.why.as_deref(), Some("A merge needs the operator."));

        // An Undo of a change goes back to the tick of the answer in force.
        let change = held(Some("a"), "b", true);
        s.apply(&change);
        s.apply(&human(
            Known::AnswerUndone(AnswerUndone {
                held: change.id.clone(),
            }),
            &ask.id,
        ));
        assert_eq!(card(&s).answer.unwrap().avoidable, Some(false));

        s.apply(
            &ev(
                ActorKind::Agent,
                Known::AskWithdrawn(AskWithdrawn {
                    reason: "answered in chat".into(),
                    answer: Some("yes, merge".into()),
                    standing: None,
                    quoted: None,
                }),
            )
            .re(&chat.id)
            .into_event(),
        );
        let w = s.asks[&chat.id].withdrawal().unwrap();
        assert_eq!(w.answer.as_deref(), Some("yes, merge"));

        let back: State = serde_json::from_value(serde_json::to_value(&s).unwrap()).unwrap();
        assert_eq!(back.asks, s.asks);
    }
}
