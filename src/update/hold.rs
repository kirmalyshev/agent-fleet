//! What holds back the update a host that follows `main` would ask itself for (#3019): each one
//! restarts the host, which is then silent until it has read its log. An update asked by hand and
//! a release never come here.

use std::path::Path;

use chrono::{DateTime, Duration, Utc};
use serde::{Deserialize, Serialize};

/// When this host last restarted into another program, in its data dir. An older program does not
/// read it.
const FILE: &str = "self-update-last.json";
/// Between two updates such a host makes by itself.
const APART: Duration = Duration::hours(1);
/// The same where the running process's own start was silent for under `SHORT_START` seconds
/// (#3081).
const APART_SHORT: Duration = Duration::minutes(5);
const SHORT_START: f64 = 5.0;
/// How long merges hold an update that could else go. After it the order of #1468 applies: new
/// gates wait for the update, the running one ends first.
pub(super) const MERGES_MAX: Duration = Duration::hours(3);
/// How long tells not rung yet do. The longest a tell waits on purpose (`state::QUIET_WAIT`): what
/// is left then waits for a busy agent or one out of reach, and a later restart helps neither.
pub(super) const TELLS_MAX: Duration = crate::state::QUIET_WAIT;
/// A time further ahead than this is wrong. Less is a clock that was put back a little.
const AHEAD: Duration = Duration::minutes(5);

#[derive(Debug, PartialEq)]
pub(super) enum Hold {
    Apart { until: DateTime<Utc>, short: bool },
    Merge(String),
    Tells(usize),
}

impl Hold {
    /// The end of the time between two updates, counted from the one at `last`, while it is ahead.
    /// `fold` is how long this process's own start was silent, `None` while it is not known.
    pub(super) fn apart(
        last: Option<DateTime<Utc>>,
        fold: Option<f64>,
        now: DateTime<Utc>,
    ) -> Option<Self> {
        let short = fold.is_some_and(|s| s < SHORT_START);
        let until = last? + if short { APART_SHORT } else { APART };
        (now < until).then_some(Self::Apart { until, short })
    }

    /// What holds an update that could go since `due`. Both limits count from there, so the two
    /// never add up.
    pub(super) fn work(
        due: DateTime<Utc>,
        now: DateTime<Utc>,
        merge: Option<String>,
        tells: usize,
    ) -> Option<Self> {
        let waited = now - due;
        match merge {
            Some(why) if waited < MERGES_MAX => Some(Self::Merge(why)),
            _ if tells > 0 && waited < TELLS_MAX => Some(Self::Tells(tells)),
            _ => None,
        }
    }

    pub(super) fn says(&self, due: DateTime<Utc>) -> String {
        let at = |t: DateTime<Utc>| t.format("%H:%M:%SZ").to_string();
        match self {
            Self::Apart { until, short } => format!(
                "this host updates by itself {}, next after {} (`agent-fleet self-update` takes it now)",
                if *short {
                    "once in 5 min, as its last start was silent under 5 s"
                } else {
                    "once an hour"
                },
                at(*until)
            ),
            Self::Merge(why) => format!("{why}; at most until {}", at(due + MERGES_MAX)),
            Self::Tells(n) => format!(
                "{n} tell(s) to agents here are not rung yet; at most until {}",
                at(due + TELLS_MAX)
            ),
        }
    }

    /// Whether `other` is a hold of the same kind: said once.
    pub(super) fn like(&self, other: &Self) -> bool {
        std::mem::discriminant(self) == std::mem::discriminant(other)
    }
}

#[derive(Serialize, Deserialize)]
struct Last {
    at: DateTime<Utc>,
}

/// When the last update was. A time that cannot be read or is ahead of `now` is an error: it holds
/// nothing, or it could hold for good.
pub(super) fn read(dir: &Path, now: DateTime<Utc>) -> Result<Option<DateTime<Utc>>, String> {
    let text = match std::fs::read(dir.join(FILE)) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(format!("{FILE}: {e}")),
    };
    let last: Last = serde_json::from_slice(&text).map_err(|e| format!("{FILE}: {e}"))?;
    if last.at - now > AHEAD {
        return Err(format!("{FILE}: {} is in the future", last.at));
    }
    Ok(Some(last.at))
}

/// Written beside and renamed, so no reader finds half a file.
pub(super) fn write(dir: &Path, at: DateTime<Utc>) -> std::io::Result<()> {
    let tmp = dir.join(format!(".{FILE}.tmp"));
    let mut f = std::fs::File::create(&tmp)?;
    std::io::Write::write_all(&mut f, &serde_json::to_vec(&Last { at })?)?;
    f.sync_all()?;
    std::fs::rename(&tmp, dir.join(FILE))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn now() -> DateTime<Utc> {
        DateTime::<Utc>::UNIX_EPOCH + Duration::days(20_000)
    }

    #[test]
    fn the_hour_runs_from_the_last_update_and_no_time_holds_nothing() {
        let min = Duration::minutes;
        let held = |ago| Hold::apart(Some(now() - min(ago)), None, now());
        assert_eq!(
            held(59),
            Some(Hold::Apart {
                until: now() + min(1),
                short: false
            })
        );
        assert_eq!(held(60), None);
        assert_eq!(Hold::apart(None, None, now()), None);
    }

    #[test]
    fn only_a_start_silent_under_five_seconds_brings_the_next_update_after_five_minutes() {
        let min = Duration::minutes;
        let held = |ago, fold| Hold::apart(Some(now() - min(ago)), fold, now());
        assert_eq!(
            held(4, Some(4.9)),
            Some(Hold::Apart {
                until: now() + min(1),
                short: true
            })
        );
        assert_eq!(held(5, Some(4.9)), None);
        for slow in [Some(5.0), None] {
            assert_eq!(
                held(5, slow),
                Some(Hold::Apart {
                    until: now() + min(55),
                    short: false
                }),
                "{slow:?}"
            );
        }
        assert_eq!(Hold::apart(None, Some(0.1), now()), None);
    }

    #[test]
    fn merges_hold_for_three_hours_and_tells_for_fifteen_minutes() {
        let merge = || Some("m".to_string());
        let held =
            |ago, merge, tells| Hold::work(now() - Duration::minutes(ago), now(), merge, tells);
        assert_eq!(held(179, merge(), 0), Some(Hold::Merge("m".into())));
        assert_eq!(held(180, merge(), 0), None);
        assert_eq!(held(14, None, 2), Some(Hold::Tells(2)));
        assert_eq!(held(15, None, 2), None);
        assert_eq!(held(0, None, 0), None);
    }

    /// Whatever the order in which merges and tells come and go.
    #[test]
    fn a_hold_by_merges_and_one_by_tells_do_not_add_up() {
        for first in [0, 1] {
            let last = (0..600)
                .filter(|m| {
                    let merge = (m % 2 == first).then(|| "m".to_string());
                    let at = now() + Duration::minutes(*m);
                    Hold::work(now(), at, merge, 1).is_some()
                })
                .max();
            assert!(last.is_some_and(|m| m < 180), "{last:?}");
        }
        // Merges past the end of the tells' limit leave the tells no new one.
        let at = now() + Duration::minutes(40);
        assert_eq!(Hold::work(now(), at, None, 5), None);
    }

    #[test]
    fn the_time_outlives_the_process_and_a_wrong_one_holds_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let d = dir.path();
        assert_eq!(read(d, now()), Ok(None), "no file");
        write(d, now()).unwrap();
        assert_eq!(read(d, now()), Ok(Some(now())));
        assert_eq!(
            std::fs::read_dir(d).unwrap().count(),
            1,
            "nothing beside it"
        );
        // A clock put back a little still counts, one put back far does not.
        assert_eq!(read(d, now() - Duration::minutes(5)), Ok(Some(now())));
        assert!(read(d, now() - Duration::minutes(6)).is_err());
        for bad in ["", "{", "{}", "{\"at\":7}"] {
            std::fs::write(d.join(FILE), bad).unwrap();
            assert!(read(d, now()).is_err(), "{bad:?}");
        }
        // The next update writes over it.
        write(d, now()).unwrap();
        assert_eq!(read(d, now()), Ok(Some(now())));
        assert!(write(&d.join("gone"), now()).is_err());
    }
}
