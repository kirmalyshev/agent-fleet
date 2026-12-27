//! #2472: the host's watch of its battery. The root coordinator is told once when the machine
//! runs on it at 20%, again at 10%, and once when AC is back. What holds heavy work meanwhile is
//! the queue's own rule (`heavy::take`).

use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde::{Deserialize, Serialize};

use crate::host::Host;
use crate::platform::Power;

const LOW: u8 = 20;
const CRITICAL: u8 = 10;
/// The time between two looks.
const LOOK: std::time::Duration = std::time::Duration::from_secs(60);
/// What was told, in the host's data dir: a restart, or a wake from hibernation, says nothing
/// twice.
const TOLD: &str = "battery.json";

/// The furthest the coordinator was told of one stretch on battery.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Told {
    #[default]
    Nothing,
    Low,
    Critical,
}

impl Told {
    /// The one table of moves: a stretch only gets worse, until AC ends it.
    fn may_become(self, to: Told) -> bool {
        use Told::*;
        matches!(
            (self, to),
            (Nothing, Low)
                | (Nothing, Critical)
                | (Low, Critical)
                | (Low, Nothing)
                | (Critical, Nothing)
        )
    }

    /// The state `power` calls for, when the table has that move. A charge that rose again
    /// while still on battery moves nothing.
    pub(crate) fn next(self, power: Power) -> Option<Told> {
        let to = match power {
            Power {
                on_battery: false, ..
            } => Told::Nothing,
            Power { percent, .. } if percent <= CRITICAL => Told::Critical,
            Power { percent, .. } if percent <= LOW => Told::Low,
            _ => return None,
        };
        self.may_become(to).then_some(to)
    }
}

/// The tell of a move to `to`: its kind and text. It gives the number of what waits and no
/// command line: an argument can be a token, and the hub keeps every tell.
fn said(host: &str, to: Told, power: Power, waiting: usize) -> (&'static str, String) {
    let held = match waiting {
        0 => "nothing waits in the heavy queue".to_string(),
        n => format!(
            "{n} waiting in the heavy queue (`agent-fleet run --heavy --list` there shows them)"
        ),
    };
    let charge = power.percent;
    match to {
        Told::Nothing => (
            "INFO",
            format!("BATTERY on {host}: AC is back, at {charge}%; {held}."),
        ),
        Told::Low | Told::Critical => (
            "BLOCKED",
            format!(
                "BATTERY on {host}: on battery at {charge}%; {held}. Plug it in: at 0% every \
                 agent on it stops at once. Running jobs are not stopped."
            ),
        ),
    }
}

fn load(dir: &Path) -> Told {
    std::fs::read(dir.join(TOLD))
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default()
}

fn save(dir: &Path, told: Told) {
    let written = serde_json::to_vec(&told)
        .map_err(anyhow::Error::from)
        .and_then(|b| Ok(std::fs::write(dir.join(TOLD), b)?));
    if let Err(e) = written {
        eprintln!("agent-fleet host: {TOLD}: {e:#}");
    }
}

/// The host's loop of this watch. A machine with no battery costs one read a minute.
pub(crate) async fn watch_loop(host: Arc<Host>) {
    let dir: PathBuf = host.cfg.data_dir.clone();
    let mut told = load(&dir);
    let mut every = tokio::time::interval(LOOK);
    every.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        every.tick().await;
        // On macOS another program says it: off the runtime's threads.
        let Ok(Some(power)) = tokio::task::spawn_blocking(crate::platform::power).await else {
            continue;
        };
        let Some(to) = told.next(power) else {
            continue;
        };
        let waiting = host
            .cfg
            .heavy_root
            .as_deref()
            .map(crate::heavy::waiting)
            .unwrap_or(0);
        let (kind, text) = said(&host.cfg.host, to, power, waiting);
        // Not sent: said again at the next look.
        if host
            .tell_ref(crate::event::COORDINATOR.into(), kind, "battery", text)
            .await
        {
            told = to;
            save(&dir, told);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn on(percent: u8) -> Power {
        Power {
            on_battery: true,
            percent,
        }
    }

    #[test]
    fn each_level_is_told_once_and_ac_once() {
        let ac = Power {
            on_battery: false,
            percent: 3,
        };
        let mut told = Told::Nothing;
        let mut moves = Vec::new();
        for p in [on(50), on(20), on(19), on(10), on(12), on(1), ac, ac, on(8)] {
            if let Some(to) = told.next(p) {
                told = to;
                moves.push((p.percent, to));
            }
        }
        use Told::*;
        assert_eq!(
            moves,
            [(20, Low), (10, Critical), (3, Nothing), (8, Critical)]
        );
        // A cable pulled and put back above the levels says nothing.
        assert_eq!(Told::Nothing.next(on(60)), None);
        assert_eq!(Told::Nothing.next(Power { percent: 60, ..ac }), None);
    }

    #[test]
    fn what_was_told_outlives_a_restart_and_a_damaged_note_tells_again() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(load(dir.path()), Told::Nothing);
        save(dir.path(), Told::Critical);
        assert_eq!(load(dir.path()), Told::Critical);
        std::fs::write(dir.path().join(TOLD), "{").unwrap();
        assert_eq!(load(dir.path()), Told::Nothing);
    }

    #[test]
    fn a_tell_says_the_charge_and_how_many_wait() {
        let (kind, text) = said("h", Told::Low, on(20), 2);
        assert_eq!(kind, "BLOCKED");
        assert_eq!(
            text,
            "BATTERY on h: on battery at 20%; 2 waiting in the heavy queue (`agent-fleet run \
             --heavy --list` there shows them). Plug it in: at 0% every agent on it stops at \
             once. Running jobs are not stopped."
        );
        let ac = Power {
            on_battery: false,
            percent: 41,
        };
        let (kind, text) = said("h", Told::Nothing, ac, 0);
        assert_eq!(kind, "INFO");
        assert_eq!(
            text,
            "BATTERY on h: AC is back, at 41%; nothing waits in the heavy queue."
        );
    }
}
