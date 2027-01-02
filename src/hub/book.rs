//! The decision book of the live hub (#2191). It takes long to read off a long log, so a thread
//! of its own reads it, on a read-only connection and a page at a time; the hub serves without it
//! until then, and reads each new event into it after.

use std::path::Path;

use anyhow::Result;

use super::{Hub, Shared};
use crate::state::State;
use crate::state::decisions::Book;
use crate::store::Store;

const PAGE: usize = 10_000;

/// Where the hub is with its book. Its state is private: [`ReadingBook::step`] is its only
/// writer (docs/STATE-MACHINES.md).
#[derive(Default)]
pub(super) struct ReadingBook(Stage);

#[derive(Default)]
enum Stage {
    #[default]
    Reading,
    Read(Book),
    /// Why the log could not be read into a book. A restart reads again.
    Failed(String),
}

pub(super) enum Step {
    Read(Book),
    Failed(String),
    /// What it was read from is gone: a commit failed (#2649).
    Again,
}

/// The table: reading ends once, read or failed.
fn next(stage: &Stage, step: Step) -> Option<Stage> {
    match (stage, step) {
        (Stage::Reading, Step::Read(book)) => Some(Stage::Read(book)),
        (Stage::Reading, Step::Failed(why)) => Some(Stage::Failed(why)),
        (_, Step::Again) => Some(Stage::Reading),
        _ => None,
    }
}

impl ReadingBook {
    /// A move the table does not list changes nothing.
    pub(super) fn step(&mut self, step: Step) {
        if let Some(next) = next(&self.0, step) {
            self.0 = next;
        }
    }

    /// Whether a reader of the log is at it.
    pub(super) fn being_read(&self) -> bool {
        matches!(self.0, Stage::Reading)
    }

    pub(super) fn get(&self) -> Option<&Book> {
        match &self.0 {
            Stage::Read(book) => Some(book),
            _ => None,
        }
    }

    pub(super) fn get_mut(&mut self) -> Option<&mut Book> {
        match &mut self.0 {
            Stage::Read(book) => Some(book),
            _ => None,
        }
    }

    /// Why there will be no book, for a view that would else leave the decisions out silently.
    pub(super) fn failure(&self) -> Option<String> {
        match &self.0 {
            Stage::Failed(_) => self.read().err(),
            _ => None,
        }
    }

    /// The book, or what to answer without it.
    pub(super) fn read(&self) -> Result<&Book, String> {
        match &self.0 {
            Stage::Reading => Err("reading the log".into()),
            Stage::Read(book) => Ok(book),
            Stage::Failed(why) => Err(format!("the decisions cannot be read: {why}")),
        }
    }

    /// As [`ReadingBook::read`], for one who is told to try again while it can help.
    pub(super) fn read_or_retry(&self) -> Result<&Book, String> {
        match &self.0 {
            Stage::Reading => Err("reading the log: try again".into()),
            _ => self.read(),
        }
    }
}

/// Starts reading the book of the log at `db`.
pub(super) fn start(hub: &Shared, db: &Path) {
    let (hub, db) = (hub.clone(), db.to_path_buf());
    std::thread::spawn(move || {
        if let Err(e) = read(&hub, &db) {
            eprintln!("agent-fleet hub: the decisions cannot be read: {e:#}");
            let mut hub = hub
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            hub.book_failed(format!("{e:#}"));
        }
    });
}

fn read(hub: &Shared, db: &Path) -> Result<()> {
    let store = Store::open_readonly(db)?;
    let (state, book, last) = crate::checkpoint::book_of(&store)?;
    hub.lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .take_book(state, book, last)
}

impl Hub {
    /// The book at once, for a test that asks the router for decisions.
    #[cfg(test)]
    pub(crate) fn read_book(&mut self) {
        self.take_book(State::default(), Book::default(), None)
            .unwrap();
    }

    pub(super) fn book_failed(&mut self, why: String) {
        self.book.step(Step::Failed(why));
        // The board built before says nothing of it.
        self.board_cache = [None, None, None];
        self.waiters.changed();
    }

    /// Takes the book read up to `last`, with the `state` at that place, and reads into it what
    /// came in since.
    pub(super) fn take_book(
        &mut self,
        mut state: State,
        mut book: Book,
        mut last: Option<String>,
    ) -> Result<()> {
        // What waits for its commit is in no log yet, and was folded already: it is read
        // after the log, unless the log gave it.
        let mut waiting = self.store.waiting();
        waiting.retain(|e| !matches!(self.store.seq_of(&e.0.id), Ok(Some(_))));
        loop {
            let events = self.store.after(last.as_deref(), PAGE)?;
            let Some(end) = events.last() else { break };
            last = Some(end.id.clone());
            for e in &events {
                waiting.retain(|w| w.0.id != e.id);
                state.apply(e);
                book.apply(&state, e);
            }
        }
        for e in &waiting {
            state.apply(&e.0);
            book.apply(&state, &e.0);
        }
        self.book.step(Step::Read(book));
        // The board was built without it.
        self.board_cache = [None, None, None];
        self.waiters.changed();
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reading_ends_once_and_says_how() {
        let ended = |step: Step| {
            let mut book = ReadingBook::default();
            book.step(step);
            book
        };
        assert_eq!(
            ReadingBook::default().read().unwrap_err(),
            "reading the log"
        );
        let mut read = ended(Step::Read(Book::default()));
        read.step(Step::Read(Book::default()));
        read.step(Step::Failed("late".into()));
        assert!(read.read().is_ok());
        let mut failed = ended(Step::Failed("no file".into()));
        failed.step(Step::Read(Book::default()));
        failed.step(Step::Failed("another".into()));
        let said = "the decisions cannot be read: no file";
        assert_eq!(failed.read().unwrap_err(), said);
        assert_eq!(failed.read_or_retry().unwrap_err(), said);
    }
}
