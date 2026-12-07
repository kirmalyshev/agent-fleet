//! Reference example of an explicit state machine. docs/STATE-MACHINES.md explains it.
//! Nothing imports it: copy the shape.

mod build {
    /// The state is one value. Data that exists in one state lives on its variant.
    #[derive(Debug, Clone, PartialEq)]
    pub enum State {
        Queued,
        Building { attempt: u32 },
        Broken { attempt: u32, error: String },
        Built { commit: String },
    }

    #[derive(Debug, Clone, PartialEq)]
    pub enum Event {
        Start { attempt: u32 },
        Succeeded { attempt: u32, commit: String },
        Failed { attempt: u32, error: String },
    }

    /// The transition table: a pair it does not list is refused. No I/O, no clock.
    pub fn next(state: &State, event: &Event) -> Option<State> {
        use Event as E;
        use State as S;
        match (state, event) {
            (S::Queued, E::Start { attempt }) => Some(S::Building { attempt: *attempt }),
            (S::Broken { attempt: old, .. }, E::Start { attempt }) if attempt > old => {
                Some(S::Building { attempt: *attempt })
            }
            (S::Building { attempt: now }, E::Succeeded { attempt, commit }) if attempt == now => {
                Some(S::Built {
                    commit: commit.clone(),
                })
            }
            (S::Building { attempt: now }, E::Failed { attempt, error }) if attempt == now => {
                Some(S::Broken {
                    attempt: *attempt,
                    error: error.clone(),
                })
            }
            _ => None,
        }
    }

    /// The owner of the value. `apply` is its only writer.
    #[derive(Debug)]
    pub struct Build(State);

    impl Build {
        pub fn new() -> Self {
            Build(State::Queued)
        }

        pub fn state(&self) -> &State {
            &self.0
        }

        /// Moves, or changes nothing and hands the refused event back to be reported.
        pub fn apply(&mut self, event: Event) -> Result<(), Event> {
            match next(&self.0, &event) {
                Some(state) => {
                    self.0 = state;
                    Ok(())
                }
                None => Err(event),
            }
        }
    }
}

use build::{Build, Event, State, next};

fn start(attempt: u32) -> Event {
    Event::Start { attempt }
}

fn succeeded(attempt: u32) -> Event {
    Event::Succeeded {
        attempt,
        commit: "abc1234".into(),
    }
}

fn failed(attempt: u32) -> Event {
    Event::Failed {
        attempt,
        error: "no space".into(),
    }
}

#[test]
fn only_the_listed_moves_are_allowed() {
    let building = State::Building { attempt: 2 };
    let broken = State::Broken {
        attempt: 2,
        error: "no space".into(),
    };
    let built = State::Built {
        commit: "abc1234".into(),
    };
    let states = [
        State::Queued,
        building.clone(),
        broken.clone(),
        built.clone(),
    ];
    // Every event as an older (1), the current (2) and a newer (3) attempt.
    let events: Vec<Event> = (1..=3)
        .flat_map(|n| [start(n), succeeded(n), failed(n)])
        .collect();
    let started = |n| (start(n), State::Building { attempt: n });
    let legal = [
        (State::Queued, started(1)),
        (State::Queued, started(2)),
        (State::Queued, started(3)),
        (building.clone(), (succeeded(2), built)),
        (building, (failed(2), broken.clone())),
        (broken, started(3)),
    ];
    for state in &states {
        for event in &events {
            let want = legal
                .iter()
                .find(|(from, (e, _))| from == state && e == event)
                .map(|(_, (_, to))| to.clone());
            assert_eq!(next(state, event), want, "{state:?} + {event:?}");
        }
    }
}

#[test]
fn an_unlisted_move_is_refused_and_changes_nothing() {
    let mut build = Build::new();
    build.apply(start(1)).unwrap();
    build.apply(succeeded(1)).unwrap();
    let built = build.state().clone();
    assert_eq!(build.apply(start(2)), Err(start(2)));
    assert_eq!(*build.state(), built);
}

#[test]
fn a_late_event_of_an_older_attempt_is_refused() {
    let mut build = Build::new();
    build.apply(start(1)).unwrap();
    build.apply(failed(1)).unwrap();
    build.apply(start(2)).unwrap();
    assert!(build.apply(succeeded(1)).is_err());
    assert!(build.apply(failed(1)).is_err());
    assert_eq!(*build.state(), State::Building { attempt: 2 });
    build.apply(failed(2)).unwrap();
    let broken = build.state().clone();
    // A late start must not rewind, nor a repeated one restart.
    assert!(build.apply(start(1)).is_err());
    assert!(build.apply(start(2)).is_err());
    assert_eq!(*build.state(), broken);
}
