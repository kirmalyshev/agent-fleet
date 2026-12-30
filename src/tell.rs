//! A tell's two state machines (#504; docs/STATE-MACHINES.md). `MailState` is where the fold
//! has a tell; `Delivery` is where the recipient's host is with ringing it. Each has one table,
//! `next`, and one writer, `apply`.

use chrono::{DateTime, Utc};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

use crate::event::MsgDelivered;
use crate::state::Msg;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Mail {
    #[serde(flatten)]
    pub msg: Msg,
    mail: MailState,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "state", rename_all = "kebab-case")]
pub enum MailState {
    /// Queued, not rung yet.
    Sent,
    /// Rung and not read: retransmitted from `at` (the last ring). `rings`: those `to` has had;
    /// `to`: the agent rung, none once its program left.
    Delivered {
        at: DateTime<Utc>,
        rings: u32,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        to: Option<String>,
        /// The last ring was proven taken (#811): the agent holds the text.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        taken: bool,
    },
    /// The coordinator digest `digest` stands for it.
    Digested { digest: String },
    /// `by`: the agent that read it.
    Read { by: String, at: DateTime<Utc> },
    /// Handed to the coordinator by the dead letter `letter`.
    DeadLettered { letter: String, at: DateTime<Utc> },
    /// Closed unrung, or by a ring that asked for no `msg.read`.
    Dropped { at: DateTime<Utc> },
}

/// What happens to a tell in the log. The guards it cannot check alone come in as flags.
#[derive(Debug, Clone, Copy)]
pub enum MailEvent<'a> {
    /// `msg.delivered`; `from_host`: written by the recipient's host.
    Ring {
        at: DateTime<Utc>,
        shown: bool,
        taken: bool,
        from_host: bool,
        to: &'a str,
    },
    /// The program of the agent it was rung to left.
    Left,
    /// The ring may no longer be in the agent's context (a compaction, a program under the
    /// same id that did not see it). Still unread, no longer `taken`.
    Untake,
    Digest {
        digest: &'a str,
    },
    /// `msg.read` of the tell, or of the digest holding it, by its recipient.
    Read {
        by: &'a str,
        at: DateTime<Utc>,
    },
    DeadLetter {
        letter: &'a str,
        at: DateTime<Utc>,
    },
    /// Closed without a ring or a read, at the recipient host's word.
    Drop {
        at: DateTime<Utc>,
    },
}

/// The transition table of the fold: a pair it does not list is refused.
pub fn next(state: &MailState, event: &MailEvent) -> Option<MailState> {
    use MailEvent as E;
    use MailState as S;
    Some(match (state, *event) {
        (
            S::Sent,
            E::Ring {
                at,
                shown,
                taken,
                from_host: true,
                to,
            },
        ) if shown => S::Delivered {
            at,
            rings: 1,
            to: Some(to.into()),
            taken,
        },
        (
            S::Sent,
            E::Ring {
                at,
                from_host: true,
                ..
            },
        ) => S::Dropped { at },
        (
            S::Delivered { rings, to: had, .. },
            E::Ring {
                at,
                shown: true,
                taken,
                from_host: true,
                to,
            },
        ) => S::Delivered {
            at,
            rings: if had.as_deref() == Some(to) {
                rings + 1
            } else {
                1
            },
            to: Some(to.into()),
            taken,
        },
        (S::Delivered { at, rings, to, .. }, E::Untake) => S::Delivered {
            at: *at,
            rings: *rings,
            to: to.clone(),
            taken: false,
        },
        // A new program holds none of the text: it is shown in full again.
        (S::Delivered { at, .. }, E::Left) => S::Delivered {
            at: *at,
            rings: 0,
            to: None,
            taken: false,
        },
        (S::Sent | S::Delivered { .. }, E::Digest { digest }) => S::Digested {
            digest: digest.into(),
        },
        (S::Sent | S::Delivered { .. } | S::Digested { .. }, E::Read { by, at }) => {
            S::Read { by: by.into(), at }
        }
        (S::Sent | S::Delivered { .. } | S::Digested { .. }, E::DeadLetter { letter, at }) => {
            S::DeadLettered {
                letter: letter.into(),
                at,
            }
        }
        (S::Sent | S::Delivered { .. }, E::Drop { at }) => S::Dropped { at },
        _ => return None,
    })
}

impl Mail {
    pub fn sent(msg: Msg) -> Self {
        Mail {
            msg,
            mail: MailState::Sent,
        }
    }

    #[cfg(test)]
    pub fn delivered(msg: Msg, at: DateTime<Utc>, rings: u32) -> Self {
        Mail {
            msg,
            mail: MailState::Delivered {
                at,
                rings,
                to: None,
                taken: false,
            },
        }
    }

    #[cfg(test)]
    pub fn read(msg: Msg, by: String, at: DateTime<Utc>) -> Self {
        Mail {
            msg,
            mail: MailState::Read { by, at },
        }
    }

    pub fn state(&self) -> &MailState {
        &self.mail
    }

    /// Moves, or changes nothing and returns `false`.
    pub fn apply(&mut self, event: MailEvent) -> bool {
        match next(&self.mail, &event) {
            Some(state) => {
                self.mail = state;
                true
            }
            None => false,
        }
    }

    /// Still on its way to its recipient: not rung, or rung and not read.
    pub fn queued(&self) -> bool {
        matches!(self.mail, MailState::Sent | MailState::Delivered { .. })
    }

    /// When it ended, for the states nothing leaves.
    pub fn ended(&self) -> Option<DateTime<Utc>> {
        match self.mail {
            MailState::Read { at, .. }
            | MailState::DeadLettered { at, .. }
            | MailState::Dropped { at } => Some(at),
            _ => None,
        }
    }
}

/// Which recipient a ring attempt was made against: the agent and its program's session
/// (`agent_session`; empty if herdr gives none). An attempt on another key is an older one.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Key {
    pub to: String,
    pub session: String,
    /// How many times the agent left its pane or changed session while this host ran. Not saved:
    /// a restarted host counts from zero again.
    #[serde(skip)]
    pub life: u64,
}

impl Key {
    /// Whether an attempt on `other` is this one. An unknown session (herdr has not said yet)
    /// matches any: resetting on it would type a ring twice.
    pub fn same(&self, other: &Key) -> bool {
        self.to == other.to
            && self.life == other.life
            && (self.session == other.session
                || self.session.is_empty()
                || other.session.is_empty())
    }
}

/// Where this host is with ringing one tell. `cycle`: the fold's ring count the attempt answers,
/// `None` for the first ring.
#[derive(Debug, Clone, Default, PartialEq)]
pub enum Delivery {
    #[default]
    Pending,
    /// The recipient cannot be typed into (blocked, a dialog): said once.
    Waiting,
    /// In the pane's mailbox, for `hook mail` to take.
    Mailed {
        key: Key,
        cycle: Option<u32>,
        file: PathBuf,
        at: DateTime<Utc>,
    },
    /// Typed into a busy pane and not seen there: never typed into this session again.
    Unseen { key: Key, cycle: Option<u32> },
    /// It reached the recipient. `ring` is the `msg.delivered` owed until the fold shows it;
    /// `written`: when it was last written.
    Delivered {
        key: Key,
        cycle: Option<u32>,
        ring: MsgDelivered,
        written: Option<std::time::Instant>,
    },
    /// Handed to the coordinator at `at`, in a digest the fold does not show yet.
    Handed { at: std::time::Instant },
}

impl Delivery {
    /// A rename (#711) changed the recipient's id, not the attempt: the attempt keeps going under
    /// the new id instead of starting over (which would type the doorbell twice). No move.
    pub fn renamed(&mut self, from: &str, to: &str) {
        let key = match self {
            Delivery::Mailed { key, .. } | Delivery::Unseen { key, .. } => key,
            Delivery::Delivered { key, ring, .. } => {
                if ring.to == from {
                    ring.to = to.to_string();
                }
                key
            }
            Delivery::Pending | Delivery::Waiting | Delivery::Handed { .. } => return,
        };
        if key.to == from {
            key.to = to.to_string();
        }
    }
}

#[derive(Debug, Clone)]
pub enum Move {
    Block,
    Post {
        key: Key,
        cycle: Option<u32>,
        file: PathBuf,
        at: DateTime<Utc>,
    },
    Unsee {
        key: Key,
        cycle: Option<u32>,
    },
    /// Typed and seen to start a turn, taken from the mailbox, or found on the screen.
    Deliver {
        key: Key,
        cycle: Option<u32>,
        ring: MsgDelivered,
    },
    /// The mailbox file taken back untouched.
    TakeBack,
    /// herdr refused the typing an `Unsee` was written ahead of.
    Untyped,
    /// This pass resolves the tell to `key` and `cycle`: an attempt on others starts over.
    Aim {
        key: Key,
        cycle: Option<u32>,
    },
    /// The `msg.delivered` owed was written now.
    Written(std::time::Instant),
    /// A digest that names it was written now.
    Hand(std::time::Instant),
    /// That digest has not folded in time: it never will.
    Lapse,
}

/// The transition table of the host: a pair it does not list is refused. A ring is never
/// typed again from `Unseen` or `Delivered` for the same key and cycle.
pub fn next_delivery(state: &Delivery, event: &Move) -> Option<Delivery> {
    use Delivery as S;
    use Move as E;
    Some(match (state, event.clone()) {
        (S::Pending, E::Block) => S::Waiting,
        (
            S::Pending | S::Waiting,
            E::Post {
                key,
                cycle,
                file,
                at,
            },
        ) => S::Mailed {
            key,
            cycle,
            file,
            at,
        },
        (S::Pending | S::Waiting, E::Unsee { key, cycle }) => S::Unseen { key, cycle },
        (S::Pending | S::Waiting, E::Deliver { key, cycle, ring }) => S::Delivered {
            key,
            cycle,
            ring,
            written: None,
        },
        (
            S::Unseen { key: k, cycle: c }
            | S::Mailed {
                key: k, cycle: c, ..
            },
            E::Deliver { key, cycle, ring },
        ) if k.same(&key) && *c == cycle => S::Delivered {
            key,
            cycle,
            ring,
            written: None,
        },
        (S::Mailed { .. }, E::TakeBack) => S::Pending,
        (
            S::Mailed {
                key: k, cycle: c, ..
            }
            | S::Unseen { key: k, cycle: c }
            | S::Delivered {
                key: k, cycle: c, ..
            },
            E::Aim { key, cycle },
        ) if !k.same(&key) || *c != cycle => S::Pending,
        // herdr has said the session since: the attempt is that session's from now on.
        (
            S::Mailed {
                key: k, cycle: c, ..
            }
            | S::Unseen { key: k, cycle: c }
            | S::Delivered {
                key: k, cycle: c, ..
            },
            E::Aim { key, cycle },
        ) if k.same(&key) && *c == cycle && k.session.is_empty() && !key.session.is_empty() => {
            let mut next = state.clone();
            if let S::Mailed { key: k, .. }
            | S::Unseen { key: k, .. }
            | S::Delivered { key: k, .. } = &mut next
            {
                *k = key;
            }
            next
        }
        // The ring was not typed after all.
        (S::Unseen { .. }, E::Untyped) => S::Pending,
        (
            S::Delivered {
                key, cycle, ring, ..
            },
            E::Written(now),
        ) => S::Delivered {
            key: key.clone(),
            cycle: *cycle,
            ring: ring.clone(),
            written: Some(now),
        },
        (S::Handed { .. }, E::Lapse) => S::Pending,
        (S::Handed { .. }, _) => return None,
        (_, E::Hand(at)) => S::Handed { at },
        _ => return None,
    })
}

/// One tell as `agent-fleet read` prints it: its original sender and time, never the reader's.
/// `from`: the sender as `State::sender` names it.
pub fn mail_line(id: &str, from: &str, m: &crate::state::Msg) -> String {
    format!(
        "{}  [fleet {}→{}] {} {}: {} (ack {id})",
        m.since.format("%Y-%m-%d %H:%M:%SZ"),
        from,
        crate::agent_id::short(&m.to),
        m.kind,
        m.reference,
        m.text
    )
}

/// A tell's line, as (how it opens, how its id opens): the form written before #1562, then the
/// one written now. Text on a screen or in a session stays in the old form for days, and a host
/// may be rolled back, so every reader takes both.
const TELL_FORMS: [(&str, &str); 2] = [("[agent-fleet ", "(event "), ("[fleet ", "(ack ")];

/// The text inside `prompt` when the whole of it is one paste as Claude Code writes a long typed
/// line; `None` for a paste with anything around it.
pub(crate) fn pasted(prompt: &str) -> Option<&str> {
    let rest = prompt.strip_prefix("<pasted_content id=\"")?;
    let (paste, body) = rest.split_once("\">\n")?;
    let end = format!("\n</pasted_content id=\"{paste}\">");
    body.trim_end().strip_suffix(&end)
}

/// The event id in a tell's line typed as a prompt, `None` for any other prompt. A long line
/// reaches the program's hooks and its transcript wrapped as a paste (#2160).
pub(crate) fn doorbell_id(prompt: &str) -> Option<&str> {
    let prompt = prompt.trim_start();
    let line = pasted(prompt).unwrap_or(prompt).trim_start();
    let (_, mark) = TELL_FORMS.iter().find(|(open, _)| line.starts_with(open))?;
    let (_, tail) = line.rsplit_once(mark)?;
    tail.split([';', ')']).next().map(str::trim)
}

/// Whether `text`, an input box's with no white space, is a doorbell of a tell `known` and
/// nothing else: one whose Enter did not land. Words before or after it are a person's.
pub(crate) fn our_ring(text: &str, known: impl Fn(&str) -> bool) -> bool {
    let tail = text.strip_suffix(";runagent-fleetread)");
    let tail = tail.or_else(|| text.strip_suffix(')'));
    text.starts_with("[fleet")
        && tail
            .and_then(|t| t.rsplit_once("(ack"))
            .is_some_and(|(_, id)| known(id))
}

/// Whether `text` names the tell `id` as a printed tell (`mail_line`) ends.
pub(crate) fn names_tell(text: &str, id: &str) -> bool {
    TELL_FORMS
        .iter()
        .any(|(_, mark)| text.contains(&format!("{mark}{id})")))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(n: i64) -> DateTime<Utc> {
        DateTime::from_timestamp(n, 0).unwrap()
    }

    #[test]
    fn a_doorbell_wrapped_as_a_paste_is_still_one() {
        let bell = "[fleet a→b] GO r#1: a long text (ack 01A)";
        let wrap =
            |text: &str| format!("<pasted_content id=\"9f\">\n{text}\n</pasted_content id=\"9f\">");
        for (what, prompt, want) in [
            ("wrapped", wrap(bell), Some("01A")),
            (
                "with blank lines around",
                format!("\n\n{}\n", wrap(bell)),
                Some("01A"),
            ),
            (
                "a person's words first",
                format!("look: {}", wrap(bell)),
                None,
            ),
            (
                "a person's words after",
                format!("{}\nwhy?", wrap(bell)),
                None,
            ),
            ("words first inside", wrap(&format!("look: {bell}")), None),
            ("cut off", wrap(bell)[..40].to_string(), None),
        ] {
            assert_eq!(doorbell_id(&prompt), want, "{what}");
        }
    }

    #[test]
    fn taken_follows_the_ring_and_is_cleared_by_left_and_untake() {
        use MailState as S;
        let ring = |taken| MailEvent::Ring {
            at: at(2),
            shown: true,
            from_host: true,
            to: "b",
            taken,
        };
        let sent = S::Sent;
        let taken = next(&sent, &ring(true)).unwrap();
        assert!(matches!(taken, S::Delivered { taken: true, .. }));
        // a re-ring carries its own value
        let re = next(&taken, &ring(false)).unwrap();
        assert!(matches!(
            re,
            S::Delivered {
                taken: false,
                rings: 2,
                ..
            }
        ));
        let re = next(&re, &ring(true)).unwrap();
        assert!(matches!(
            re,
            S::Delivered {
                taken: true,
                rings: 3,
                ..
            }
        ));
        // Left clears it (and the ring count)
        assert!(matches!(
            next(&re, &MailEvent::Left),
            Some(S::Delivered {
                taken: false,
                rings: 0,
                to: None,
                ..
            })
        ));
        // Untake clears it and keeps the rest
        assert!(matches!(
            next(&re, &MailEvent::Untake),
            Some(S::Delivered {
                taken: false,
                rings: 3,
                to: Some(_),
                ..
            })
        ));
        // Untake moves nothing else
        assert!(next(&sent, &MailEvent::Untake).is_none());
    }

    #[test]
    fn the_fold_allows_only_the_listed_moves() {
        use MailState as S;
        let delivered = S::Delivered {
            at: at(1),
            rings: 1,
            to: Some("b".into()),
            taken: false,
        };
        let digested = S::Digested { digest: "g".into() };
        let finals = [
            S::Read {
                by: "b".into(),
                at: at(1),
            },
            S::DeadLettered {
                letter: "l".into(),
                at: at(1),
            },
            S::Dropped { at: at(1) },
        ];
        let ring = |shown, from_host| MailEvent::Ring {
            at: at(2),
            shown,
            from_host,
            to: "b",
            taken: false,
        };
        let events = [
            ring(true, true),
            ring(false, true),
            ring(true, false),
            ring(false, false),
            MailEvent::Digest { digest: "g" },
            MailEvent::Read { by: "b", at: at(2) },
            MailEvent::DeadLetter {
                letter: "l",
                at: at(2),
            },
            MailEvent::Left,
        ];
        // Which events (by index) each state accepts.
        let legal = [
            (S::Sent, vec![0, 1, 4, 5, 6]),
            (delivered, vec![0, 4, 5, 6, 7]),
            (digested, vec![5, 6]),
        ]
        .into_iter()
        .chain(finals.into_iter().map(|s| (s, Vec::new())));
        for (state, ok) in legal {
            for (i, e) in events.iter().enumerate() {
                assert_eq!(
                    next(&state, e).is_some(),
                    ok.contains(&i),
                    "{state:?} {e:?}"
                );
            }
        }
    }

    #[test]
    fn the_host_allows_only_the_listed_moves_and_refuses_an_older_attempt() {
        use Delivery as S;
        let key = |s: &str| Key {
            to: "a".into(),
            session: s.into(),
            life: 0,
        };
        let ring = MsgDelivered {
            to: "a".into(),
            observed: crate::event::AgentState::Working,
            rung: None,
            attempts: Some(1),
            ack: true,
            session: None,
            taken: false,
        };
        let post = Move::Post {
            key: key("1"),
            cycle: None,
            file: "f".into(),
            at: at(1),
        };
        let unsee = Move::Unsee {
            key: key("1"),
            cycle: None,
        };
        let deliver = |s| Move::Deliver {
            key: key(s),
            cycle: None,
            ring: ring.clone(),
        };
        let aim = |s, cycle| Move::Aim { key: key(s), cycle };
        let now = std::time::Instant::now();
        let mailed = next_delivery(&S::Pending, &post).unwrap();
        let unseen = next_delivery(&S::Pending, &unsee).unwrap();
        let delivered = next_delivery(&S::Pending, &deliver("1")).unwrap();
        let events = [
            Move::Block,        // 0
            post,               // 1
            unsee,              // 2
            deliver("1"),       // 3
            deliver("2"),       // 4: another session's
            Move::TakeBack,     // 5
            aim("1", None),     // 6: the same attempt
            aim("2", None),     // 7
            aim("1", Some(1)),  // 8
            Move::Written(now), // 9
            Move::Hand(now),    // 10
            Move::Untyped,      // 11
            Move::Lapse,        // 12
        ];
        let legal = [
            (S::Pending, vec![0, 1, 2, 3, 4, 10]),
            (S::Waiting, vec![1, 2, 3, 4, 10]),
            (mailed, vec![3, 5, 7, 8, 10]),
            (unseen, vec![3, 7, 8, 10, 11]),
            (delivered, vec![7, 8, 9, 10]),
            (S::Handed { at: now }, vec![12]),
        ];
        // A session herdr has not said yet is not a new attempt.
        assert!(next_delivery(&legal[3].0, &aim("", None)).is_none());
        // An attempt made before herdr said the session takes the first one said, and only that.
        let early = next_delivery(
            &S::Pending,
            &Move::Unsee {
                key: key(""),
                cycle: None,
            },
        )
        .unwrap();
        let named = next_delivery(&early, &aim("1", None)).unwrap();
        assert!(matches!(&named, S::Unseen { key: k, .. } if k.session == "1"));
        assert_eq!(next_delivery(&named, &aim("2", None)), Some(S::Pending));
        // The same session after the agent left its pane is another attempt.
        let again = Key {
            life: 1,
            ..key("1")
        };
        assert!(!again.same(&key("1")));
        for (state, ok) in legal {
            for (i, e) in events.iter().enumerate() {
                assert_eq!(
                    next_delivery(&state, e).is_some(),
                    ok.contains(&i),
                    "{state:?} event {i}"
                );
            }
        }
    }
}
