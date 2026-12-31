//! What is on the screen, and which call may change it. A board is loaded only from the app's
//! own page, and its forwarder (its port) is dropped only while that page is up: a web view
//! sends a cookie of `127.0.0.1` to every port of it, and another app can take a freed one.

use std::future::Future;
use std::sync::{Mutex, MutexGuard};

/// The moves, and no other: `App` or `Kept` to `Board` (`show`); `Board` to `Kept` (`leave`);
/// `Kept` to `Board` (`back`); `Kept` to `App` (`release`, when the forwarder is dropped).
#[derive(Debug, Default, PartialEq, Eq)]
pub enum Place {
    /// The app's page, with no board behind it.
    #[default]
    App,
    /// The app's page over a board that is kept: its forwarder and what the web view holds of it
    /// are as they were, and `at` is where it was left.
    Kept {
        origin: String,
        at: String,
    },
    Board {
        origin: String,
    },
}

#[derive(Default)]
pub struct Way {
    place: Place,
    turn: u64,
}

/// One call's turn. A later call, or the person going elsewhere, takes it away.
#[derive(Clone, Copy)]
pub struct Turn(u64);

/// Its number, as the log names a visit.
impl std::fmt::Display for Turn {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.0.fmt(f)
    }
}

impl Way {
    /// A call of the app's page. `by`: who asks, for the log, as in the two below.
    ///
    /// While a board is up it changes nothing, and its turn never holds: the page it comes from is
    /// on its way out. Tauri sends a call again whose answer a navigation cut off (iOS), so the
    /// call that showed the board can come twice, and the second must not end the first one's visit.
    pub fn ask(&mut self, by: &'static str) -> Turn {
        self.cancel(by);
        Turn(self.turn)
    }

    /// Every call made before this is stale. Of the app's page too: nothing while a board is up.
    pub fn cancel(&mut self, by: &'static str) {
        if matches!(self.place, Place::Board { .. }) {
            return crate::told(&format!("way: visit {} stays, over {by}", self.turn));
        }
        self.turn += 1;
    }

    /// The log's line when `by` ends the turn whose board is up: from here on no late answer of
    /// that visit acts.
    fn over(&self, by: &str) -> Option<String> {
        let up = matches!(self.place, Place::Board { .. });
        up.then(|| format!("way: visit {} of the board is over, by {by}", self.turn))
    }

    /// To the app's page, from a board that was at `at`; it is kept. Not one that was still at its
    /// launch address: it never got the launch's cookie, so it is opened anew.
    pub fn leave(&mut self, at: Option<String>, by: &'static str) {
        if let Some(over) = self.over(by) {
            crate::told(&over);
        }
        self.turn += 1;
        if let Place::Board { origin } = &self.place {
            let root = format!("{origin}/");
            let launching = format!("{root}__launch");
            self.place = match at {
                Some(at) if at.starts_with(&launching) => Place::App,
                at => Place::Kept {
                    at: at.filter(|at| at.starts_with(&root)).unwrap_or(root),
                    origin: origin.clone(),
                },
            };
        }
    }

    /// The kept board's forwarder is dropped: there is nothing to go back to.
    pub fn release(&mut self) {
        if matches!(self.place, Place::Kept { .. }) {
            self.place = Place::App;
        }
    }

    /// From the app's page back to the kept board, if the call still holds: where to load.
    pub fn back(&mut self, turn: Turn) -> Option<String> {
        if !self.holds(turn) {
            return None;
        }
        let Place::Kept { origin, at } = &self.place else {
            return None;
        };
        let at = at.clone();
        self.place = Place::Board {
            origin: origin.clone(),
        };
        Some(at)
    }

    /// Whether the board the call `turn` showed is still the one up, so that an answer it left
    /// waiting may act. Not once the board was left.
    pub fn still_up(&self, turn: Turn) -> bool {
        turn.0 == self.turn && matches!(self.place, Place::Board { .. })
    }

    /// The visit of the board that is up.
    #[cfg(any(target_os = "android", target_os = "ios"))]
    pub fn up(&self) -> Option<Turn> {
        matches!(self.place, Place::Board { .. }).then_some(Turn(self.turn))
    }

    pub fn kept(&self) -> bool {
        matches!(self.place, Place::Kept { .. })
    }

    /// Whether the call may still go on: it is the newest, and no board has been shown.
    pub fn holds(&self, turn: Turn) -> bool {
        turn.0 == self.turn && !matches!(self.place, Place::Board { .. })
    }

    /// From the app's page to the board, if the call still holds.
    fn show(&mut self, turn: Turn, origin: String) -> bool {
        let holds = self.holds(turn);
        if holds {
            self.place = Place::Board { origin };
        }
        holds
    }

    /// The origin of the board that is shown.
    pub fn board(&self) -> Option<&str> {
        match &self.place {
            Place::App | Place::Kept { .. } => None,
            Place::Board { origin } => Some(origin),
        }
    }
}

pub fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

/// `work`, for a person who stays: `None` when they went elsewhere while it ran. It runs to its
/// end all the same, so what it kept is kept.
pub async fn unless_left<T>(way: &Mutex<Way>, work: impl Future<Output = T>) -> Option<T> {
    let turn = lock(way).ask("a pairing");
    let done = work.await;
    lock(way).holds(turn).then_some(done)
}

/// Opens a board: `probe` asks the hub, `make` clears the web view and makes the forwarder and
/// its origin, `go` loads it. `open` holds the forwarder of the last board; it is replaced only
/// by a call that still holds once it has the lock, and `stale` is the answer to the others.
pub async fn switch<F, E>(
    way: &Mutex<Way>,
    open: &tokio::sync::Mutex<Option<F>>,
    probe: impl Future<Output = Result<(), E>>,
    make: impl Future<Output = Result<(F, String), E>>,
    go: impl FnOnce(&F) -> Result<(), E>,
    stale: E,
) -> Result<(), E> {
    let turn = lock(way).ask("the opening of a hub");
    let mut open = open.lock().await;
    if !lock(way).holds(turn) {
        return Err(stale);
    }
    probe.await?;
    if !lock(way).holds(turn) {
        return Err(stale);
    }
    lock(way).release();
    *open = None;
    let (made, origin) = make.await?;
    if !lock(way).show(turn, origin) {
        return Err(stale);
    }
    let gone = go(&made);
    if gone.is_err() {
        let mut way = lock(way);
        way.leave(None, "a board that did not load");
        way.release();
    }
    *open = Some(made);
    gone
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use tokio::sync::oneshot;

    use super::*;

    #[derive(Default)]
    struct App {
        way: Mutex<Way>,
        open: tokio::sync::Mutex<Option<&'static str>>,
        /// The boards loaded, and the forwarders made.
        shown: Mutex<Vec<&'static str>>,
        made: Mutex<Vec<&'static str>>,
    }

    /// A call to open `hub`, whose probe answers when the sender says so.
    fn call(
        app: &Arc<App>,
        hub: &'static str,
    ) -> (
        oneshot::Sender<()>,
        tokio::task::JoinHandle<Result<(), &'static str>>,
    ) {
        let (answer, answered) = oneshot::channel();
        let app = app.clone();
        let task = tokio::spawn(async move {
            switch(
                &app.way,
                &app.open,
                async {
                    answered.await.ok();
                    Ok(())
                },
                async {
                    lock(&app.made).push(hub);
                    Ok((hub, hub.to_owned()))
                },
                |hub| {
                    lock(&app.shown).push(hub);
                    Ok(())
                },
                "stale",
            )
            .await
        });
        (answer, task)
    }

    async fn settle() {
        for _ in 0..10 {
            tokio::task::yield_now().await;
        }
    }

    #[test]
    fn a_late_answer_acts_only_while_the_board_of_its_way_back_is_up() {
        let mut way = Way::default();
        let turn = way.ask("a test");
        assert!(way.show(turn, "http://127.0.0.1:1".into()));
        let again = |way: &mut Way| {
            way.leave(Some("http://127.0.0.1:1/goals".into()), "a test");
            let turn = way.ask("a test");
            assert!(way.back(turn).is_some());
            assert!(way.still_up(turn));
            turn
        };

        // The same call once more, and what the page did after its answer: the board is up still.
        let back = again(&mut way);
        let twice = way.ask("a test");
        assert_eq!(way.back(twice), None);
        way.ask("a test");
        way.cancel("a test");
        assert!(way.still_up(back));

        // The list.
        let back = again(&mut way);
        way.leave(None, "a test");
        assert!(!way.still_up(back));

        // The list, then the same hub again: A, the list, A.
        let first = again(&mut way);
        let second = again(&mut way);
        assert!(!way.still_up(first) && way.still_up(second));

        // Another hub.
        way.leave(None, "a test");
        way.release();
        let other = way.ask("a test");
        assert!(way.show(other, "http://127.0.0.1:2".into()));
        assert!(!way.still_up(second) && way.still_up(other));
    }

    #[test]
    fn who_ended_a_visit_is_said_once_with_its_number() {
        let mut way = Way::default();
        let turn = way.ask("a test");
        assert_eq!(way.over("a test"), None);
        assert!(way.show(turn, "http://127.0.0.1:1".into()));
        assert_eq!(
            way.over("a press").as_deref(),
            Some("way: visit 1 of the board is over, by a press")
        );
        way.leave(None, "a press");
        assert_eq!(way.over("a later call"), None);
    }

    #[tokio::test]
    async fn of_two_calls_at_once_only_the_later_one_opens_a_board() {
        let app = Arc::new(App::default());
        let (first, one) = call(&app, "a");
        settle().await;
        let (second, two) = call(&app, "b");
        settle().await;
        first.send(()).ok();
        second.send(()).ok();
        assert_eq!(one.await.unwrap(), Err("stale"));
        assert_eq!(two.await.unwrap(), Ok(()));
        assert_eq!(*lock(&app.made), ["b"]);
        assert_eq!(*lock(&app.shown), ["b"]);
    }

    #[tokio::test]
    async fn a_call_queued_behind_a_shown_board_leaves_its_port_alone() {
        let app = Arc::new(App::default());
        let (first, one) = call(&app, "a");
        first.send(()).ok();
        assert_eq!(one.await.unwrap(), Ok(()));
        // Sent by the app's page before it was gone, and here only now.
        let (second, two) = call(&app, "b");
        second.send(()).ok();
        assert_eq!(two.await.unwrap(), Err("stale"));
        assert_eq!(*app.open.lock().await, Some("a"));
        assert_eq!(*lock(&app.made), ["a"]);
    }

    #[tokio::test]
    async fn work_the_person_left_ends_and_is_not_answered() {
        let app = Arc::new(App::default());
        let (finish, finished) = oneshot::channel();
        let working = tokio::spawn({
            let app = app.clone();
            async move {
                unless_left(&app.way, async {
                    finished.await.ok();
                    lock(&app.made).push("paired");
                })
                .await
            }
        });
        settle().await;
        lock(&app.way).cancel("a test");
        finish.send(()).ok();
        assert_eq!(working.await.unwrap(), None);
        assert_eq!(*lock(&app.made), ["paired"]);
        assert_eq!(unless_left(&app.way, async { 1 }).await, Some(1));
    }

    #[tokio::test]
    async fn a_cancelled_call_shows_nothing() {
        let app = Arc::new(App::default());
        let (first, one) = call(&app, "a");
        settle().await;
        lock(&app.way).cancel("a test");
        first.send(()).ok();
        assert_eq!(one.await.unwrap(), Err("stale"));
        assert!(lock(&app.shown).is_empty());
        assert_eq!(lock(&app.way).board(), None);
    }

    #[test]
    fn a_board_left_for_the_list_is_gone_back_to_where_it_was_until_it_is_released() {
        let mut way = Way::default();
        let turn = way.ask("a test");
        assert!(way.show(turn, "http://127.0.0.1:1".to_owned()));
        way.leave(Some("http://127.0.0.1:1/#tasks".to_owned()), "a test");
        assert!(way.kept() && way.board().is_none());
        let stale = way.ask("a test");
        let turn = way.ask("a test");
        assert_eq!(way.back(stale), None);
        assert_eq!(way.back(turn).as_deref(), Some("http://127.0.0.1:1/#tasks"));
        assert_eq!(way.board(), Some("http://127.0.0.1:1"));
        // From elsewhere than the board's own origin: its first page.
        way.leave(Some("http://127.0.0.1:2/".to_owned()), "a test");
        let turn = way.ask("a test");
        assert_eq!(way.back(turn).as_deref(), Some("http://127.0.0.1:1/"));
        way.leave(None, "a test");
        way.release();
        let turn = way.ask("a test");
        assert_eq!(way.back(turn), None);
        // Left before the launch ended: nothing to go back to.
        assert!(way.show(turn, "http://127.0.0.1:1".to_owned()));
        way.leave(Some("http://127.0.0.1:1/__launch?k=0".to_owned()), "a test");
        assert!(!way.kept());
    }
}
