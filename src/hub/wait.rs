//! `/board?wait=<seconds>` (#1534): a request that already holds the board is kept until the hub
//! has another one, so a change shows without waiting for the page's next poll.

use std::sync::Arc;
use std::time::Duration;

use tokio::sync::{OwnedSemaphorePermit, Semaphore, watch};

/// The longest a request is kept. The page gives a request 30 s, so a held one has 10 s to arrive.
pub(super) const HOLD: Duration = Duration::from_secs(20);
/// Requests kept at once; past it one is answered at once, and its page polls.
const HELD: usize = 32;
/// The board is built at most this often for kept requests, however many there are.
pub(super) const BUILD_EVERY: Duration = Duration::from_secs(1);

pub(super) struct Waiters {
    /// Moves on every change the board may show. `None`: the hub is about to replace itself, and
    /// nothing is kept from then on.
    changed: watch::Sender<Option<u64>>,
    places: Arc<Semaphore>,
}

impl Default for Waiters {
    fn default() -> Self {
        Self {
            changed: watch::Sender::new(Some(0)),
            places: Arc::new(Semaphore::new(HELD)),
        }
    }
}

impl Waiters {
    pub(super) fn changed(&self) {
        self.changed.send_modify(|at| *at = at.map(|n| n + 1));
    }

    pub(super) fn release(&self) {
        self.changed.send_replace(None);
    }

    /// A place to be kept in, and the changes from now on; `None` when there is no place.
    pub(super) fn keep(&self) -> Option<(OwnedSemaphorePermit, watch::Receiver<Option<u64>>)> {
        let changes = self.changed.subscribe();
        changes.borrow().is_some().then_some(())?;
        Some((self.places.clone().try_acquire_owned().ok()?, changes))
    }
}
