//! The move of a running fleet from panes into services, and back (#1901), as one value with one
//! table (docs/STATE-MACHINES.md), in `setup-record.json`. Only `setup` writes it, under the lock
//! of the move. A state is entered before its work starts, so it says where a broken-off run
//! was, never what runs now: each run looks first.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use super::made::{Proven, Role};

/// Why the hub and the host go back into panes: it says what else is undone.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Back {
    /// A step failed: lingering goes off again, if this move turned it on.
    Failed,
    /// The person asked: lingering stays on.
    Asked,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub(super) enum At {
    /// The hub and the host run in panes, or there is nothing of them yet.
    #[default]
    Panes,
    /// The units are being written, and tmux's is enabled.
    Written,
    /// The hub leaves its pane for its service.
    HubMoving,
    HubMoved,
    /// The host leaves its pane for its service.
    HostMoving,
    /// Both services are proven; the two panes are being closed.
    HostMoved,
    Services,
    GoingBack {
        why: Back,
    },
    /// `--remove` takes everything away. It ends with the value gone.
    Removing,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub(super) struct Shift {
    /// One per run that moves; a write of an older one is refused.
    #[serde(default)]
    pub attempt: u32,
    #[serde(flatten)]
    pub at: At,
}

/// What the person said yes to, for a run that goes on with a move another one began.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub(super) struct Consent {
    /// The text of each unit, by its name.
    pub units: BTreeMap<String, String>,
    /// The processes to be ended.
    pub processes: Vec<(Role, Proven)>,
    /// The move on this yes turned lingering on: the way back of a failed one turns it off.
    #[serde(default)]
    pub lingered: bool,
}

impl Consent {
    /// Whether the yes still holds for `now`: the same units, and no process to be ended that it
    /// did not name. One that has ended since is no new question.
    pub(super) fn holds(&self, now: &Consent) -> bool {
        self.units == now.units && now.processes.iter().all(|p| self.processes.contains(p))
    }
}

/// Where a fleet with no value recorded stands: one set up with services from the start has
/// their units on record and nothing else.
pub(super) fn unrecorded(has_services: bool) -> Shift {
    let at = if has_services {
        At::Services
    } else {
        At::Panes
    };
    Shift { attempt: 0, at }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Event {
    /// A run takes the move over, from wherever it stands.
    Start { attempt: u32 },
    /// The state the run enters next.
    Enter { attempt: u32, at: At },
}

/// The transition table: a pair it does not list is refused. No I/O, no clock.
pub(super) fn next(shift: Shift, event: Event) -> Option<Shift> {
    use At as A;
    match event {
        Event::Start { attempt } => (attempt > shift.attempt).then_some(Shift { attempt, ..shift }),
        Event::Enter { attempt, at } => {
            let listed = matches!(
                (shift.at, at),
                (A::Panes, A::Written)
                    | (A::Written, A::HubMoving)
                    | (A::HubMoving, A::HubMoved)
                    | (A::HubMoved, A::HostMoving)
                    | (A::HostMoving, A::HostMoved)
                    | (A::HostMoved, A::Services)
                    // A step that failed.
                    | (
                        A::Written | A::HubMoving | A::HubMoved | A::HostMoving | A::HostMoved,
                        A::GoingBack { why: Back::Failed },
                    )
                    | (A::Services, A::GoingBack { why: Back::Asked })
                    | (A::GoingBack { .. }, A::Panes)
                    // From everywhere, a `--remove` that was broken off included.
                    | (_, A::Removing)
            );
            (listed && attempt == shift.attempt).then_some(Shift { at, ..shift })
        }
    }
}

/// What a state that is not at rest says, with the command that goes on.
pub(super) fn unfinished(at: At) -> Option<&'static str> {
    match at {
        At::Panes | At::Services => None,
        At::Removing => {
            Some("`agent-fleet setup --remove` was begun and not finished: run it again")
        }
        At::GoingBack { .. } => Some(
            "the way back from services into panes stopped on the way: run `agent-fleet setup` \
             to finish it",
        ),
        At::Written | At::HubMoving | At::HubMoved | At::HostMoving | At::HostMoved => Some(
            "the move into services stopped on the way: run `agent-fleet setup --service` to \
             finish it",
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FORWARD: [At; 7] = [
        At::Panes,
        At::Written,
        At::HubMoving,
        At::HubMoved,
        At::HostMoving,
        At::HostMoved,
        At::Services,
    ];
    const FAILED: At = At::GoingBack { why: Back::Failed };
    const ASKED: At = At::GoingBack { why: Back::Asked };

    fn all() -> Vec<At> {
        let mut all = FORWARD.to_vec();
        all.extend([FAILED, ASKED, At::Removing]);
        all
    }

    fn entered(from: At, to: At) -> bool {
        let shift = Shift {
            attempt: 1,
            at: from,
        };
        next(shift, Event::Enter { attempt: 1, at: to }).is_some()
    }

    #[test]
    fn a_yes_holds_for_the_same_units_and_no_new_process() {
        let process = |pid| {
            let started = chrono::DateTime::from_timestamp(1, 0).unwrap();
            (Role::Hub, Proven { pid, started })
        };
        let of = |text: &str, pids: &[u32]| Consent {
            lingered: false,
            units: [("hub".to_string(), text.to_string())].into(),
            processes: pids.iter().copied().map(process).collect(),
        };
        let said = of("a", &[1, 2]);
        assert!(said.holds(&of("a", &[1, 2])));
        assert!(said.holds(&of("a", &[2])));
        assert!(!said.holds(&of("a", &[2, 3])));
        assert!(!said.holds(&of("b", &[1, 2])));
    }

    /// The whole table.
    #[test]
    fn the_move_takes_only_the_listed_steps() {
        for from in all() {
            for to in all() {
                let forward = FORWARD.windows(2).any(|w| w == [from, to]);
                let failed = to == FAILED && FORWARD[1..6].contains(&from);
                let asked = to == ASKED && from == At::Services;
                let home = matches!(from, At::GoingBack { .. }) && to == At::Panes;
                let listed = forward || failed || asked || home || to == At::Removing;
                assert_eq!(entered(from, to), listed, "{from:?} {to:?}");
            }
        }
    }

    #[test]
    fn a_run_that_takes_over_keeps_the_state_and_shuts_the_older_one_out() {
        let shift = Shift {
            attempt: 1,
            at: At::HubMoving,
        };
        let newer = next(shift, Event::Start { attempt: 2 }).unwrap();
        assert_eq!(newer.at, At::HubMoving);
        let late = Event::Enter {
            attempt: 1,
            at: At::HubMoved,
        };
        assert_eq!(next(newer, late), None);
        assert_eq!(next(newer, Event::Start { attempt: 2 }), None);
    }

    #[test]
    fn every_state_on_the_way_names_the_command_and_is_read_back() {
        for at in all() {
            let at_rest = matches!(at, At::Panes | At::Services);
            assert_eq!(unfinished(at).is_none(), at_rest, "{at:?}");
            let shift = Shift { attempt: 3, at };
            let text = serde_json::to_string(&shift).unwrap();
            assert_eq!(serde_json::from_str::<Shift>(&text).unwrap(), shift);
        }
    }
}
