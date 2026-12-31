//! `/board?since=<ETag>` (#3117): only the entries of the board that changed since the one the
//! asker holds.
//!
//! No old board is kept: one table says of each entry when it last changed, and a ring says when
//! each board that was sent was the newest. Both are of the one board the table was last given,
//! and they change together, behind the lock the caller holds. Whatever they cannot answer for
//! gets the whole board.

use std::collections::{BTreeMap, VecDeque};
use std::fmt;
use std::time::Instant;

use axum::body::Bytes;
use serde::Deserialize;
use serde::de::{Deserializer, MapAccess, Visitor};
use serde_json::value::RawValue;

/// Boards a delta can start from. A busy hub builds one a second at most for kept requests.
const RING: usize = 1024;
/// Removed entries remembered, over all maps.
const GONE: usize = 4096;
/// How many keys name an entry at most: `state`, `tasks`, `task:p/1`. What is deeper is sent with
/// its entry.
const DEPTH: usize = 3;

/// One build of the board, without its `now`.
pub(super) struct Newest {
    pub at: Instant,
    pub etag: String,
    pub body: Bytes,
}

/// The table and the ring of one kind of board (the task window, or all tasks). Only a request
/// with `since` gives it a board.
pub(super) struct Deltas {
    ring_len: usize,
    gone_len: usize,
    now: Option<Table>,
}

impl Default for Deltas {
    fn default() -> Self {
        Self::with_limits(RING, GONE)
    }
}

struct Table {
    newest: Newest,
    /// Counts the boards the table was given; an entry's `at` is one of these.
    turn: u64,
    root: Object,
    /// Each board's `ETag` and turn, oldest first.
    ring: VecDeque<(String, u64)>,
    /// The turn of the newest removal forgotten: a delta from before it would miss one.
    forgot: u64,
}

/// A JSON object whose entries are told apart.
#[derive(Default)]
struct Object {
    /// In the board's order.
    entries: Vec<(String, Entry)>,
    /// Removed keys, and when.
    gone: BTreeMap<String, u64>,
    /// When a key last came, went or moved.
    keys_at: u64,
    /// The keys were not ascending once, so an asker cannot tell a new one's place.
    unsorted: bool,
}

struct Entry {
    /// When the value became another. For an `object`: when it became one, its own entries say
    /// the rest.
    at: u64,
    value: Bytes,
    object: Option<Object>,
}

impl Deltas {
    fn with_limits(ring_len: usize, gone_len: usize) -> Self {
        Self {
            ring_len,
            gone_len,
            now: None,
        }
    }

    /// The `ETag` and the body, without `now`, for an asker that holds `since`. `board` may be
    /// older than what another request already brought here; then that one is answered with.
    pub(super) fn answer(&mut self, board: Newest, since: &str, whole: bool) -> (String, Bytes) {
        let sent = (board.etag.clone(), board.body.clone());
        if self.take(board).is_err() {
            self.now = None;
        }
        let Some(table) = &self.now else {
            return sent;
        };
        let newest = &table.newest;
        let body = table
            .delta(since, whole)
            .unwrap_or_else(|| newest.body.clone());
        (newest.etag.clone(), body)
    }

    fn take(&mut self, board: Newest) -> serde_json::Result<()> {
        let mut table = match self.now.take() {
            Some(mut table) if table.newest.at >= board.at || table.newest.etag == board.etag => {
                table.newest.at = table.newest.at.max(board.at);
                self.now = Some(table);
                return Ok(());
            }
            Some(table) => table,
            None => Table {
                newest: Newest {
                    at: board.at,
                    etag: String::new(),
                    body: Bytes::new(),
                },
                turn: 0,
                root: Object::default(),
                ring: VecDeque::new(),
                forgot: 0,
            },
        };
        table.turn += 1;
        table.root = Object::read(Some(table.root), &board.body, table.turn, 1)?;
        table.ring.push_back((board.etag.clone(), table.turn));
        if table.ring.len() > self.ring_len {
            table.ring.pop_front();
        }
        let mut gone = Vec::new();
        table.root.removals(&mut gone);
        if gone.len() > self.gone_len {
            gone.sort_unstable();
            table.forgot = gone[gone.len() - self.gone_len - 1];
            table.root.forget(table.forgot);
        }
        table.newest = board;
        self.now = Some(table);
        Ok(())
    }
}

impl Table {
    /// `None`: only the whole board will do.
    fn delta(&self, since: &str, whole: bool) -> Option<Bytes> {
        let (etag, since) = self
            .ring
            .iter()
            .rev()
            .find(|(etag, _)| bare(etag) == bare(since))?;
        if *since < self.forgot {
            return None;
        }
        let mut changes = Vec::new();
        self.root.changes(*since, &mut Vec::new(), &mut changes);
        let mut out = format!("{{\"since\":{},\"delta\":[", text(etag)).into_bytes();
        out.extend_from_slice(&changes.join(&b","[..]));
        out.push(b']');
        let board = &self.newest.body;
        if out.len() > board.len() / 2 {
            return None;
        }
        if whole {
            out.extend_from_slice(b",\"whole\":");
            out.extend_from_slice(board);
        }
        out.push(b'}');
        Some(out.into())
    }
}

impl Object {
    /// The object in `body`, whose entries are named by `depth` keys, after `old`.
    fn read(old: Option<Self>, body: &Bytes, turn: u64, depth: usize) -> serde_json::Result<Self> {
        let is_new = old.is_none();
        let old = old.unwrap_or_default();
        let keys: Vec<String> = old.entries.iter().map(|(key, _)| key.clone()).collect();
        let mut before: BTreeMap<String, Entry> = old.entries.into_iter().collect();
        let mut gone = old.gone;
        let mut entries = Vec::with_capacity(keys.len());
        for (key, value) in serde_json::from_slice::<Pairs>(body)?.0 {
            // A slice of the new body, also where nothing changed: the old one is let go.
            let value = body.slice_ref(value.get().as_bytes());
            let was = before.remove(&key);
            gone.remove(&key);
            let entry = if depth < DEPTH && value.starts_with(b"{") {
                let (at, inside) = match was {
                    Some(Entry {
                        at,
                        object: Some(o),
                        ..
                    }) => (at, Some(o)),
                    _ => (turn, None),
                };
                let object = Some(Self::read(inside, &value, turn, depth + 1)?);
                Entry { at, value, object }
            } else {
                let at = match was {
                    Some(e) if e.object.is_none() && e.value == value => e.at,
                    _ => turn,
                };
                Entry {
                    at,
                    value,
                    object: None,
                }
            };
            entries.push((key, entry));
        }
        gone.extend(before.into_keys().map(|key| (key, turn)));
        let is_same = !is_new && keys.iter().eq(entries.iter().map(|(key, _)| key));
        Ok(Self {
            gone,
            keys_at: if is_same { old.keys_at } else { turn },
            unsorted: old.unsorted || !entries.is_sorted_by(|a, b| a.0 < b.0),
            entries,
        })
    }

    /// One change for each object with entries that came, went or are others since then, an outer
    /// object before those in it.
    fn changes<'a>(&'a self, since: u64, at: &mut Vec<&'a str>, out: &mut Vec<Vec<u8>>) {
        let set: Vec<_> = self.entries.iter().filter(|(_, e)| e.at > since).collect();
        let gone: Vec<_> = self.gone.iter().filter(|(_, at)| **at > since).collect();
        let is_ordered = self.unsorted && self.keys_at > since;
        if is_ordered || !set.is_empty() || !gone.is_empty() {
            let mut change = format!("{{\"at\":{}", list(at.iter().copied())).into_bytes();
            if !set.is_empty() {
                let set: Vec<Vec<u8>> = set
                    .into_iter()
                    .map(|(key, e)| [text(key).as_bytes(), b":", &e.value].concat())
                    .collect();
                change.extend_from_slice(b",\"set\":{");
                change.extend_from_slice(&set.join(&b","[..]));
                change.push(b'}');
            }
            if !gone.is_empty() {
                let gone = list(gone.into_iter().map(|(key, _)| key.as_str()));
                change.extend_from_slice(format!(",\"gone\":{gone}").as_bytes());
            }
            if is_ordered {
                let order = list(self.entries.iter().map(|(key, _)| key.as_str()));
                change.extend_from_slice(format!(",\"order\":{order}").as_bytes());
            }
            change.push(b'}');
            out.push(change);
        }
        for (key, entry) in &self.entries {
            if let Some(object) = entry.object.as_ref().filter(|_| entry.at <= since) {
                at.push(key);
                object.changes(since, at, out);
                at.pop();
            }
        }
    }

    fn objects(&self) -> impl Iterator<Item = &Self> {
        self.entries.iter().filter_map(|(_, e)| e.object.as_ref())
    }

    fn removals(&self, out: &mut Vec<u64>) {
        out.extend(self.gone.values());
        self.objects().for_each(|o| o.removals(out));
    }

    fn forget(&mut self, until: u64) {
        self.gone.retain(|_, at| *at > until);
        let inside = self.entries.iter_mut();
        inside
            .filter_map(|(_, e)| e.object.as_mut())
            .for_each(|o| o.forget(until));
    }
}

/// An object's entries in its order, their values unread.
struct Pairs<'a>(Vec<(String, &'a RawValue)>);

impl<'de: 'a, 'a> Deserialize<'de> for Pairs<'a> {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct Read;
        impl<'de> Visitor<'de> for Read {
            type Value = Pairs<'de>;
            fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
                f.write_str("an object")
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                let mut pairs = Vec::new();
                while let Some(pair) = map.next_entry()? {
                    pairs.push(pair);
                }
                Ok(Pairs(pairs))
            }
        }
        d.deserialize_map(Read)
    }
}

/// An `ETag` without its marks, so `since` may be the header's value or only what it names.
fn bare(etag: &str) -> &str {
    super::weak_etag(etag).trim_matches('"')
}

fn text(s: &str) -> String {
    serde_json::Value::from(s).to_string()
}

fn list<'a>(keys: impl Iterator<Item = &'a str>) -> String {
    serde_json::Value::from_iter(keys).to_string()
}

#[cfg(test)]
mod tests;
