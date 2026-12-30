//! The two tables of a tell that waits for an answer, below both of their users: a question
//! between agents here (`state/owed.rs`, #2967) and a tell across hubs (`state/peers.rs`, #2570).
//! How far the tell got is `TellPhase`, how far the reminding of it got is `Chase`.

use super::*;

/// How far a tell got. `Answered` is final; a `Failed` one (dead-lettered or dropped) can still
/// be answered by whoever was handed it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "state", rename_all = "kebab-case")]
pub enum TellPhase {
    Sent,
    Delivered { at: DateTime<Utc> },
    Read { at: DateTime<Utc> },
    Answered { at: DateTime<Utc> },
    Failed { at: DateTime<Utc> },
}

impl TellPhase {
    /// The transition table: `None` refuses, so a late or repeated receipt changes nothing.
    pub fn next(&self, to: TellPhase) -> Option<TellPhase> {
        use TellPhase as P;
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

    /// When it got there; `None` while it is only sent.
    pub fn at(&self) -> Option<DateTime<Utc>> {
        match *self {
            Self::Sent => None,
            Self::Delivered { at }
            | Self::Read { at }
            | Self::Answered { at }
            | Self::Failed { at } => Some(at),
        }
    }

    /// Where a doorbell here stands. `None`: it is not rung yet, or a digest stands for it.
    pub(super) fn of_mail(m: &MailState) -> Option<TellPhase> {
        match m {
            MailState::Delivered { at, .. } => Some(Self::Delivered { at: *at }),
            MailState::Read { at, .. } => Some(Self::Read { at: *at }),
            MailState::DeadLettered { at, .. } | MailState::Dropped { at } => {
                Some(Self::Failed { at: *at })
            }
            MailState::Sent | MailState::Digested { .. } => None,
        }
    }
}

/// How far the reminding of an unanswered tell got: the one who owes is rung at most once, then
/// the sender is told at most once.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "at_step", rename_all = "kebab-case")]
pub enum Chase {
    #[default]
    Quiet,
    /// `tell`: the `STILL-WAITING` that rang.
    RungOwer {
        tell: String,
        at: DateTime<Utc>,
    },
    ToldSender,
}

pub enum ChaseMove<'a> {
    Rang { tell: &'a str, at: DateTime<Utc> },
    Told,
}

impl Chase {
    /// The transition table; `None`: refused.
    pub fn next(&self, e: &ChaseMove) -> Option<Chase> {
        match (self, e) {
            (Self::Quiet, ChaseMove::Rang { tell, at }) => Some(Self::RungOwer {
                tell: (*tell).into(),
                at: *at,
            }),
            // Straight from `Quiet` where ringing the one who owes makes no sense.
            (Self::Quiet | Self::RungOwer { .. }, ChaseMove::Told) => Some(Self::ToldSender),
            _ => None,
        }
    }

    pub fn is_quiet(&self) -> bool {
        *self == Self::Quiet
    }

    pub fn told(&self) -> bool {
        *self == Self::ToldSender
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_phase_table_lists_every_legal_move_and_no_other() {
        let at = DateTime::from_timestamp(9, 0).unwrap();
        let all = [
            TellPhase::Sent,
            TellPhase::Delivered { at },
            TellPhase::Read { at },
            TellPhase::Answered { at },
            TellPhase::Failed { at },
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
    fn the_chase_table_lists_every_legal_move_and_no_other() {
        let at = DateTime::from_timestamp(9, 0).unwrap();
        let rung = |tell: &str| Chase::RungOwer {
            tell: tell.into(),
            at,
        };
        let rang = ChaseMove::Rang { tell: "new", at };
        for (from, on_rang, on_told) in [
            (Chase::Quiet, Some(rung("new")), Some(Chase::ToldSender)),
            (rung("old"), None, Some(Chase::ToldSender)),
            (Chase::ToldSender, None, None),
        ] {
            assert_eq!(from.next(&rang), on_rang, "{from:?} rang");
            assert_eq!(from.next(&ChaseMove::Told), on_told, "{from:?} told");
        }
    }
}
