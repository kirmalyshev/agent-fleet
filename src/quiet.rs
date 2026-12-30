//! The quiet clock of a pane: how long a finished agent's screen has stood still. The host keeps
//! one per process, and the `task.ended` retire (`idle`) asks it.

use std::collections::BTreeMap;

use chrono::{DateTime, Duration, Utc};

/// A lookup of a rule's retire under way (`idle`): whose it is, the rest it was asked for, and
/// why the agent is kept.
pub(crate) struct PrAsking {
    pub(crate) agent: String,
    pub(crate) stretch: String,
    pub(crate) why: tokio::task::JoinHandle<Option<String>>,
}

/// How long a finished agent's pane must show the same screen and an empty input box before
/// the `task.ended` retire asks (#1390). Any input restarts it.
pub const QUIET_BEFORE_RETIRE: Duration = Duration::minutes(5);

/// Per candidate for the `task.ended` retire, what its pane showed and since when. Host memory
/// only: a restarted host starts the clock again.
#[derive(Debug, Default)]
pub(crate) struct Quiet(pub(crate) BTreeMap<String, Seen>);

#[derive(Debug)]
pub(crate) struct Seen {
    stretch: DateTime<Utc>,
    screen: String,
    since: DateTime<Utc>,
    /// When this stretch's first screen was seen: a changed screen keeps it.
    first: DateTime<Utc>,
}

#[derive(Debug, PartialEq)]
pub(crate) enum Pane {
    /// Quiet long enough to ask.
    Ripe,
    /// The clock runs.
    Waiting,
    /// Watched past `QUIET_BEFORE_RETIRE` and still changing: not about to be retired.
    Restless,
}

impl Quiet {
    /// What `id` showing `screen` in this idle stretch says about retiring it.
    pub(crate) fn observe(
        &mut self,
        id: &str,
        stretch: DateTime<Utc>,
        screen: String,
        now: DateTime<Utc>,
    ) -> Pane {
        let seen = self.0.get(id).filter(|q| q.stretch == stretch);
        let first = seen.map_or(now, |q| q.first);
        let since = seen.filter(|q| q.screen == screen).map_or(now, |q| q.since);
        self.0.insert(
            id.into(),
            Seen {
                stretch,
                screen,
                since,
                first,
            },
        );
        if now - since >= QUIET_BEFORE_RETIRE {
            Pane::Ripe
        } else if now - first >= QUIET_BEFORE_RETIRE {
            Pane::Restless
        } else {
            Pane::Waiting
        }
    }

    #[cfg(test)]
    pub(crate) fn age(&mut self, by: Duration) {
        for q in self.0.values_mut() {
            q.since -= by;
            q.first -= by;
        }
    }
}

/// What the fleet typed lately, as `(target, when)`: the calls of this process that send keys.
static TYPED: std::sync::Mutex<std::collections::VecDeque<(String, DateTime<Utc>)>> =
    std::sync::Mutex::new(std::collections::VecDeque::new());

/// How far from the fleet's own typing a read of the terminal is still its: a terminal's time
/// of last read moves in steps of some seconds.
const FLEET_KEYS_SLACK: Duration = Duration::seconds(10);

/// How late after the first question the watch may begin and still have seen all of it.
const WATCH_LATE: Duration = Duration::minutes(1);

/// Notes a multiplexer call that types into a pane, so that it is not taken for a person's.
pub(crate) fn note_typing(method: &str, params: &serde_json::Value, at: DateTime<Utc>) {
    let types = matches!(
        method,
        "agent.prompt"
            | "agent.send"
            | "agent.send_keys"
            | "pane.send_text"
            | "pane.send_input"
            | "pane.send_keys"
    );
    let target = params["target"].as_str().or(params["pane_id"].as_str());
    let Some(target) = target.filter(|_| types) else {
        return;
    };
    let mut typed = TYPED.lock().unwrap();
    typed.push_back((target.to_string(), at));
    if typed.len() > 512 {
        typed.pop_front();
    }
}

/// Whether the fleet typed into one of `targets` about `at`.
pub(crate) fn fleet_typed(targets: &[&str], at: DateTime<Utc>) -> bool {
    TYPED.lock().unwrap().iter().any(|(target, when)| {
        targets.contains(&target.as_str()) && (at - *when).abs() <= FLEET_KEYS_SLACK
    })
}

/// Per agent at a prompt, what the host saw of a person at its window (#2891). Host memory
/// only: a restarted host watches anew, and counts the time from there.
#[derive(Debug)]
pub(crate) struct Keys {
    seen: BTreeMap<String, Watched>,
    /// Since when this host knows what it typed itself.
    up: DateTime<Utc>,
}

impl Default for Keys {
    fn default() -> Self {
        Self {
            seen: BTreeMap::new(),
            up: Utc::now(),
        }
    }
}

#[derive(Debug)]
struct Watched {
    first: DateTime<Utc>,
    from: DateTime<Utc>,
    person: Option<DateTime<Utc>>,
    /// A key that was not the fleet's, or one that cannot be told, since the turn that ended at
    /// the first question began.
    began: bool,
}

impl Keys {
    /// Since when `id`, whose first question was at `first`, is proven to have been left alone,
    /// once its terminal is seen last read at `input` at `now`. `by_fleet`: that read was of the
    /// fleet's own typing. A time that cannot be read is a person's, now. And whether a person
    /// began the turn that began at `begun`: not known, as of a turn from before this host, is
    /// a person.
    pub(crate) fn alone_since(
        &mut self,
        id: &str,
        first: DateTime<Utc>,
        input: Option<DateTime<Utc>>,
        by_fleet: bool,
        now: DateTime<Utc>,
        begun: Option<DateTime<Utc>>,
    ) -> (DateTime<Utc>, bool) {
        let new = || Watched {
            first,
            from: now,
            person: None,
            began: false,
        };
        let up = self.up;
        let w = self.seen.entry(id.to_string()).or_insert_with(new);
        if w.first != first {
            *w = new();
        }
        match input {
            None => w.person = Some(now),
            Some(at) if at > first && !by_fleet => w.person = w.person.max(Some(at)),
            Some(_) => {}
        }
        let watched = if w.from - first > WATCH_LATE {
            w.from
        } else {
            first
        };
        w.began |= begun.is_none_or(|begun| {
            begun < up || input.is_none_or(|at| !by_fleet && at >= begun - crate::state::TURN_SLACK)
        });
        (w.person.map_or(watched, |at| at.max(watched)), w.began)
    }
}

#[cfg(test)]
mod keys_tests {
    use super::*;

    /// #2891: a person's key starts the time anew, the fleet's ring does not, and a terminal
    /// that cannot be read counts as a person.
    #[test]
    fn only_a_persons_key_or_an_unread_terminal_moves_the_clock() {
        let first: DateTime<Utc> = "2026-12-29T23:00:00Z".parse().unwrap();
        let at = |min| first + Duration::minutes(min);
        let ring = serde_json::json!({ "target": "keys-test" });
        note_typing("agent.prompt", &ring, at(5));
        assert!(fleet_typed(&["keys-test"], at(5)));
        assert!(!fleet_typed(&["keys-test"], at(7)));
        assert!(!fleet_typed(&["other"], at(5)));
        let mut keys = Keys {
            seen: BTreeMap::new(),
            up: at(-60),
        };
        let mut seen = |input, by_fleet, now| {
            let begun = Some(at(-1));
            keys.alone_since("a", first, input, by_fleet, now, begun).0
        };
        assert_eq!(seen(Some(first), false, at(0)), first);
        assert_eq!(seen(Some(at(5)), true, at(5)), first, "the host's ring");
        assert_eq!(seen(Some(at(8)), false, at(9)), at(8), "a person's key");
        assert_eq!(seen(None, false, at(12)), at(12), "unreadable");
        // A host that began to watch late, as after a restart, counts from there.
        let began = |up, input, by_fleet| {
            let mut keys = Keys {
                seen: BTreeMap::new(),
                up,
            };
            keys.alone_since("a", first, input, by_fleet, at(20), Some(at(-1)))
        };
        assert_eq!(began(at(-60), Some(first), false).0, at(20));
        // Who began the turn: a person's key does, the fleet's does not, and a turn from
        // before this host is not known.
        assert!(began(at(-60), Some(at(-1)), false).1);
        assert!(!began(at(-60), Some(at(-1)), true).1);
        assert!(!began(at(-60), Some(at(-9)), false).1, "an older key");
        assert!(
            began(first, Some(at(-9)), false).1,
            "a host that came later"
        );
    }
}
