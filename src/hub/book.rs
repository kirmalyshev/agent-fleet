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

/// Starts reading the book of the log at `db`.
pub(super) fn start(hub: &Shared, db: &Path) {
    let (hub, db) = (hub.clone(), db.to_path_buf());
    std::thread::spawn(move || {
        if let Err(e) = read(&hub, &db) {
            eprintln!("agent-fleet hub: the decisions cannot be read: {e:#}");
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
    /// Takes the book read up to `last`, with the `state` at that place, and reads into it what
    /// came in since.
    pub(super) fn take_book(
        &mut self,
        mut state: State,
        mut book: Book,
        mut last: Option<String>,
    ) -> Result<()> {
        loop {
            let events = self.store.after(last.as_deref(), PAGE)?;
            let Some(end) = events.last() else { break };
            last = Some(end.id.clone());
            for e in &events {
                state.apply(e);
                book.apply(&state, e);
            }
        }
        self.book = Some(book);
        // The board was built without it.
        self.board_cache = [None, None];
        self.waiters.changed();
        Ok(())
    }
}
