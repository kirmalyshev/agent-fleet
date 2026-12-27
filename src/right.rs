//! Putting a bare program right after a loss (#2215): where one agent's recovery is, as one
//! state with its transition table, and the arguments it is started with again. No I/O, no
//! clock; the host runs it (`host/restart/right.rs`).

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

/// How often a start is tried, and how many cut runs end a recovery.
pub const TRIES: u32 = 3;

/// Where one agent's recovery is. No entry: nothing is wrong, or nothing was tried.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "stage", rename_all = "snake_case")]
pub enum Stage {
    /// To be put right once it comes to rest. `since`: when it was first seen.
    Due {
        tries: u32,
        since: DateTime<Utc>,
        /// No run before this: claude showed its exit dialog at the last `/exit`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        not_before: Option<DateTime<Utc>>,
    },
    /// The restart run `run` works on it.
    Running {
        tries: u32,
        since: DateTime<Utc>,
        run: String,
    },
    /// No further try. Ends when the program is seen right again.
    GivenUp { why: String },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Move {
    /// Its program runs bare and may be put right.
    Seen(DateTime<Utc>),
    /// A run starts, at that time.
    Begin(String, DateTime<Utc>),
    /// Its program had background work to stop: not left, and not asked again before then.
    Busy(String, DateTime<Utc>),
    /// The run typed nothing that counts: try again later.
    Refused(String),
    Failed(String, String),
    /// The run is gone with no end: the host stopped under it.
    Cut,
    Done(String),
    /// Its program is seen right.
    Fine,
}

impl Stage {
    /// The transition table from `now` (`None`: no entry). `None` refuses the move, as does a
    /// late one of an older run.
    pub fn next(now: Option<&Stage>, m: &Move) -> Option<Option<Stage>> {
        use Stage as S;
        Some(match (now, m) {
            (None, Move::Seen(at)) => Some(S::Due {
                tries: 0,
                since: *at,
                not_before: None,
            }),
            (
                Some(S::Due {
                    tries,
                    since,
                    not_before,
                }),
                Move::Begin(run, at),
            ) if not_before.is_none_or(|t| *at >= t) => Some(S::Running {
                tries: *tries,
                since: *since,
                run: run.clone(),
            }),
            (Some(S::Running { tries, since, run }), Move::Busy(of, until)) if run == of => {
                Some(S::Due {
                    tries: *tries,
                    since: *since,
                    not_before: Some(*until),
                })
            }
            (Some(S::Running { tries, since, run }), Move::Refused(of)) if run == of => {
                Some(S::Due {
                    tries: *tries,
                    since: *since,
                    not_before: None,
                })
            }
            (Some(S::Running { run, .. }), Move::Failed(of, why)) if run == of => {
                Some(S::GivenUp { why: why.clone() })
            }
            (Some(S::Running { tries, since, .. }), Move::Cut) => Some(match tries + 1 {
                n if n < TRIES => S::Due {
                    tries: n,
                    since: *since,
                    not_before: None,
                },
                _ => S::GivenUp {
                    why: format!("the host stopped under its restart {TRIES} times"),
                },
            }),
            (Some(S::Running { run, .. }), Move::Done(of)) if run == of => None,
            (Some(S::Due { .. } | S::GivenUp { .. }), Move::Fine) => None,
            _ => return None,
        })
    }
}

/// `args` without the model they choose.
fn without_model(args: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    let mut rest = args.iter();
    while let Some(a) = rest.next() {
        if a == "--model" || a == "-m" {
            rest.next();
        } else if !a.starts_with("--model=") {
            out.push(a.clone());
        }
    }
    out
}

/// What a start is made with again: the profile's arguments as they read now, the fleet's own
/// from the record, and the record's model over the profile's.
pub fn start_args(profile: &[String], fleet: &[String], model: Option<&str>) -> Vec<String> {
    let chosen = model
        .map(str::to_string)
        .or_else(|| crate::starts::model_of(profile));
    let mut args = without_model(profile);
    args.extend(without_model(fleet));
    if let Some(m) = chosen {
        args.extend(["--model".to_string(), m]);
    }
    args
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(a: &[&str]) -> Vec<String> {
        a.iter().map(|a| a.to_string()).collect()
    }

    #[test]
    fn the_recovery_table_lists_every_legal_move_and_no_other() {
        use Stage as S;
        let at = DateTime::<Utc>::default();
        let due = |tries| S::Due {
            tries,
            since: at,
            not_before: None,
        };
        let later = at + chrono::Duration::minutes(30);
        let held = S::Due {
            tries: 0,
            since: at,
            not_before: Some(later),
        };
        let running = |tries| S::Running {
            tries,
            since: at,
            run: "r".into(),
        };
        let gave = |why: &str| S::GivenUp { why: why.into() };
        let cut = gave("the host stopped under its restart 3 times");
        let moves = [
            Move::Seen(at),
            Move::Begin("r".into(), at),
            Move::Refused("r".into()),
            Move::Failed("r".into(), "w".into()),
            Move::Cut,
            Move::Done("r".into()),
            Move::Fine,
            Move::Refused("older".into()),
            Move::Failed("older".into(), "w".into()),
            Move::Done("older".into()),
            Move::Busy("r".into(), later),
            Move::Busy("older".into(), later),
            Move::Begin("r".into(), later),
        ];
        let legal = [
            (None, 0, Some(due(0))),
            (Some(due(0)), 1, Some(running(0))),
            (Some(due(0)), 6, None),
            (Some(running(0)), 2, Some(due(0))),
            (Some(running(0)), 3, Some(gave("w"))),
            (Some(running(0)), 4, Some(due(1))),
            (Some(running(2)), 2, Some(due(2))),
            (Some(running(2)), 3, Some(gave("w"))),
            (Some(running(2)), 4, Some(cut.clone())),
            (Some(running(0)), 5, None),
            (Some(running(2)), 5, None),
            (Some(gave("w")), 6, None),
            (Some(due(0)), 12, Some(running(0))),
            (Some(running(0)), 10, Some(held.clone())),
            (
                Some(running(2)),
                10,
                Some(S::Due {
                    tries: 2,
                    since: at,
                    not_before: Some(later),
                }),
            ),
            (Some(held.clone()), 12, Some(running(0))),
            (Some(held.clone()), 6, None),
        ];
        let stages = [
            None,
            Some(due(0)),
            Some(running(0)),
            Some(running(2)),
            Some(gave("w")),
            Some(held.clone()),
        ];
        for from in &stages {
            for (i, m) in moves.iter().enumerate() {
                let want = legal
                    .iter()
                    .find(|(f, n, _)| f == from && *n == i)
                    .map(|(.., to)| to.clone());
                assert_eq!(S::next(from.as_ref(), m), want, "{from:?} {m:?}");
            }
        }
    }

    #[test]
    fn the_records_model_wins_and_the_profiles_arguments_are_read_again() {
        let got = start_args(
            &args(&["--model", "old", "--verbose"]),
            &args(&["--settings", "s"]),
            Some("new"),
        );
        assert_eq!(
            got,
            args(&["--verbose", "--settings", "s", "--model", "new"])
        );
        let got = start_args(&args(&["--model", "p"]), &[], None);
        assert_eq!(got, args(&["--model", "p"]));
        for form in [&["-m", "p"][..], &["--model=p"]] {
            let got = start_args(&args(form), &[], None);
            assert_eq!(got, args(&["--model", "p"]), "{form:?}");
        }
        assert_eq!(start_args(&[], &[], None), Vec::<String>::new());
    }
}
