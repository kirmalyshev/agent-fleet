//! What is kept while a machine's coordinator has left its pane and no new one runs (#3163), and
//! how it stands in the rotation file. The host looks again by it: `host::vacancy`.

use chrono::{DateTime, TimeDelta, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::ended::Held;

/// Data of `Rotation::Vacant`, kept on `Rotating` too while a try to end it runs.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Vacancy {
    /// The coordinator's agent id: the new one takes its name.
    pub agent: String,
    /// The pane the old session left. Only looked at: a person may write there by now.
    pub pane: String,
    pub since: DateTime<Utc>,
    /// Why no new one runs, as of the last look or try.
    pub reason: String,
    /// The same for a person: no path, no id.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub words: Option<String>,
    /// The old session's handover: hours later it is better than none.
    pub handover: String,
    /// The starts tried since.
    #[serde(default)]
    pub tries: u32,
    /// No start before this.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next: Option<DateTime<Utc>>,
    /// What tells the old session apart: no start before its records say that it ended.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) old: Option<Held>,
    /// What a try made and did not take away. No other try before nothing runs in it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub made: Option<Made>,
}

/// The pane a try made for the new session.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Made {
    pub pane: String,
    pub workspace: String,
}

/// How long after the `tries`th failed start the next one waits.
pub(crate) fn pause(tries: u32) -> TimeDelta {
    TimeDelta::minutes(match tries {
        0 => 0,
        1 => 1,
        2 => 2,
        3 => 5,
        _ => 10,
    })
}

/// The state in the file: a `Vacant` is written as the `failed` at its shell that a program from
/// before it reads, with the whole beside it.
pub(super) fn to_file(rotation: &super::Rotation) -> serde_json::Result<Value> {
    let whole = serde_json::to_value(rotation)?;
    let super::Rotation::Vacant {
        attempt,
        session,
        vacancy,
    } = rotation
    else {
        return Ok(whole);
    };
    let mut told = serde_json::to_value(super::Rotation::Failed {
        attempt: *attempt,
        session: session.clone(),
        reason: vacancy.reason.clone(),
        at_shell: true,
        at: vacancy.since,
    })?;
    told["vacant"] = whole;
    Ok(told)
}

pub(super) fn from_file(text: &str) -> serde_json::Result<super::Rotation> {
    let mut told: Value = serde_json::from_str(text)?;
    match told.get_mut("vacant").map(Value::take) {
        Some(whole) if told["state"] == "failed" => serde_json::from_value(whole),
        _ => serde_json::from_value(told),
    }
}

#[cfg(test)]
mod tests {
    use super::super::{Rotation, RotationEvent as Move, Step, next_rotation};
    use super::*;

    fn at(minute: i64) -> DateTime<Utc> {
        DateTime::from_timestamp(1_800_000_000 + minute * 60, 0).unwrap()
    }

    fn vacancy() -> Vacancy {
        Vacancy {
            agent: "agent:h/s/coordinator".into(),
            pane: "w:1".into(),
            since: at(0),
            reason: "why".into(),
            words: None,
            handover: "note".into(),
            tries: 0,
            next: None,
            old: None,
            made: None,
        }
    }

    fn vacant(attempt: u32) -> Rotation {
        Rotation::Vacant {
            attempt,
            session: "old".into(),
            vacancy: Box::new(vacancy()),
        }
    }

    fn rotating(attempt: u32, step: Step, again: bool) -> Rotation {
        Rotation::Rotating {
            attempt,
            session: "old".into(),
            agent: "agent:h/s/coordinator".into(),
            pid: 1,
            pid_started: None,
            started: at(0),
            step,
            handover: "note".into(),
            pane: "w:1".into(),
            old: None,
            again: again.then(|| Box::new(vacancy())),
        }
    }

    const EXIT: Step = Step::ExitSent {
        dialog_answered: false,
    };

    /// Every move of `attempt` and `session`, by name.
    fn moves(attempt: u32, session: &str) -> Vec<(&'static str, Move)> {
        let session = || session.to_string();
        let reason = || "no".to_string();
        let gone = |at_shell| Move::ChildGone {
            attempt,
            session: session(),
            reason: reason(),
            at_shell,
            at: at(5),
        };
        let fail = |at_shell| Move::Fail {
            attempt,
            session: session(),
            reason: reason(),
            at_shell,
            at: at(5),
        };
        let made = Made {
            pane: "n1:p1".into(),
            workspace: "n1".into(),
        };
        vec![
            ("fail", fail(false)),
            ("fail at shell", fail(true)),
            ("child gone", gone(false)),
            ("child gone at shell", gone(true)),
            (
                "again",
                Move::Again {
                    attempt,
                    session: session(),
                    pid: 2,
                    pid_started: None,
                    started: at(5),
                },
            ),
            (
                "made",
                Move::Made {
                    attempt,
                    session: session(),
                    made: Some(made),
                },
            ),
            (
                "cleared",
                Move::Made {
                    attempt,
                    session: session(),
                    made: None,
                },
            ),
            (
                "held",
                Move::Held {
                    attempt,
                    session: session(),
                    reason: reason(),
                    words: None,
                },
            ),
            (
                "adopt",
                Move::Adopt {
                    attempt,
                    session: session(),
                    vacancy: Box::new(vacancy()),
                },
            ),
            (
                "old back",
                Move::OldBack {
                    attempt,
                    session: session(),
                    at: at(5),
                },
            ),
            (
                "finish",
                Move::Finish {
                    attempt,
                    session: session(),
                    new_session: None,
                },
            ),
            (
                "start",
                Move::Start {
                    session: session(),
                    attempt,
                    agent: "a".into(),
                    pid: 2,
                    pid_started: None,
                    started: at(5),
                    handover: String::new(),
                    pane: "w:1".into(),
                },
            ),
            (
                "nudge",
                Move::Nudge {
                    session: session(),
                    at: at(5),
                    why: "due".into(),
                },
            ),
        ]
    }

    fn name(r: &Rotation) -> &'static str {
        match r {
            Rotation::Idle { .. } => "idle",
            Rotation::Nudged { .. } => "nudged",
            Rotation::Rotating { .. } => "rotating",
            Rotation::Vacant { .. } => "vacant",
            Rotation::Done { .. } => "done",
            Rotation::Failed { .. } => "failed",
        }
    }

    /// Every move that is legal, with where it ends; all others are refused.
    fn legal(from: &Rotation, attempt: u32, session: &str) -> Vec<(&'static str, &'static str)> {
        moves(attempt, session)
            .iter()
            .filter_map(|(what, m)| Some((*what, name(&next_rotation(from, m).ok()?))))
            .collect()
    }

    #[test]
    fn only_a_coordinator_that_is_up_ends_a_vacancy() {
        let here = [
            ("cleared", "vacant"),
            ("held", "vacant"),
            // The old one is up again, in its pane.
            ("old back", "failed"),
        ];
        assert_eq!(legal(&vacant(3), 3, "old"), here);
        assert_eq!(legal(&vacant(3), 4, "old"), [("again", "rotating")]);
        // A late word of an older attempt, a skipped one, another session.
        for (attempt, session) in [(2, "old"), (5, "old"), (3, "other"), (4, "other")] {
            assert_eq!(
                legal(&vacant(3), attempt, session),
                [],
                "{attempt} {session}"
            );
        }
        let up = |session: &str| {
            let session = session.into();
            next_rotation(&vacant(3), &Move::NewIncarnation { session })
        };
        assert_eq!(up("new").unwrap(), Rotation::Idle { last_attempt: 3 });
        assert!(up("old").is_err());
    }

    /// Condition 1: whatever the pane says, and however it ends.
    #[test]
    fn a_failed_try_and_a_first_attempt_past_the_old_ones_end_are_vacant() {
        let ends = |to| {
            [
                ("fail", to),
                ("fail at shell", "vacant"),
                ("child gone", to),
                ("child gone at shell", "vacant"),
            ]
        };
        let starting = || Step::Starting { tries: 1 };
        for (step, again, to) in [
            (Step::WaitingRest, false, "failed"),
            (EXIT, false, "failed"),
            (Step::Stalled { since: at(1) }, false, "failed"),
            (Step::OldGone, false, "vacant"),
            (starting(), false, "vacant"),
            (EXIT, true, "vacant"),
            (Step::OldGone, true, "vacant"),
            (starting(), true, "vacant"),
        ] {
            let from = rotating(3, step, again);
            let mut found = legal(&from, 3, "old");
            found.retain(|(what, _)| !["made", "cleared", "finish"].contains(what));
            assert_eq!(found, ends(to), "{from:?}");
            assert_eq!(
                legal(&from, 2, "old"),
                [],
                "a late word of an older attempt"
            );
        }
    }

    #[test]
    fn a_try_waits_for_its_pause_and_for_what_the_last_one_made() {
        let again = |started| Move::Again {
            attempt: 4,
            session: "old".into(),
            pid: 2,
            pid_started: None,
            started,
        };
        let mut from = rotating(3, EXIT, true);
        for (n, wait) in [1, 2, 5, 10, 10].into_iter().enumerate() {
            if let Rotation::Rotating { again: Some(v), .. } = &mut from {
                v.tries = n as u32;
            }
            let fail = &moves(3, "old")[0].1;
            let now = next_rotation(&from, fail).unwrap();
            assert!(
                next_rotation(&now, &again(at(5 + wait - 1))).is_err(),
                "{n}"
            );
            assert!(next_rotation(&now, &again(at(5 + wait))).is_ok(), "{n}");
        }
        let mut left = vacant(3);
        if let Rotation::Vacant { vacancy, .. } = &mut left {
            vacancy.made = Some(Made {
                pane: "n1:p1".into(),
                workspace: "n1".into(),
            });
        }
        assert!(next_rotation(&left, &again(at(60))).is_err());
    }

    /// The wire rule: a program from before `Vacant` reads the failure at its shell, and what it
    /// wrote reads here.
    #[test]
    fn the_file_reads_as_a_failure_for_an_older_program() {
        let now = vacant(3);
        let file = to_file(&now).unwrap();
        assert_eq!(from_file(&file.to_string()).unwrap(), now);
        let older: Rotation = serde_json::from_value(file).unwrap();
        let failed = Rotation::Failed {
            attempt: 3,
            session: "old".into(),
            reason: "why".into(),
            at_shell: true,
            at: at(0),
        };
        assert_eq!(older, failed);
        let file = to_file(&failed).unwrap().to_string();
        assert!(!file.contains("vacant"), "{file}");
        assert_eq!(from_file(&file).unwrap(), failed);
        let before = r#"{"state":"rotating","attempt":1,"session":"s","agent":"a","pid":1,
            "started":"2026-12-31T00:00:00Z","step":{"step":"old_gone"},"handover":"h",
            "pane":"w:1"}"#;
        if let Ok(old) = from_file(before) {
            assert!(matches!(old, Rotation::Rotating { again: None, .. }));
        }
    }
}
