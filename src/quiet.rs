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
