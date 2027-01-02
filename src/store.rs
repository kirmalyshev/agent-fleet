//! Append-only SQLite log, idempotent on event id. Used by the hub and by every host replica.

use std::collections::HashSet;
use std::path::Path;
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::Duration;

use anyhow::{Context, Result};
use chrono::{DateTime, SecondsFormat, Utc};
use rusqlite::{Connection, OptionalExtension, params};

use crate::event::{Body, Event};

/// Which journal lines are asked for; what is `None` asks for any.
#[cfg_attr(not(test), allow(dead_code))]
#[derive(Debug, Default)]
pub struct JournalSought<'a> {
    /// The day in UTC.
    pub day: Option<chrono::NaiveDate>,
    pub author: Option<&'a str>,
    pub task: Option<&'a str>,
    pub goal: Option<&'a str>,
}

#[cfg_attr(not(test), allow(dead_code))]
impl JournalSought<'_> {
    fn holds(&self, e: &Event) -> bool {
        let goal = match &e.body {
            Body::Known(k) => k.goal(),
            Body::Unknown(_) => return false,
        };
        self.day.is_none_or(|d| e.ts.date_naive() == d)
            && self.author.is_none_or(|a| e.actor.id == a)
            && self.task.is_none_or(|t| e.task.as_deref() == Some(t))
            && self.goal.is_none_or(|g| goal == Some(g))
    }
}

/// A write that waits for the common commit (#2649).
#[derive(Clone)]
pub enum Held {
    Event(Arc<(Event, String)>),
    Meta(String, String),
    /// The text of a `said.kept`, in one unit with its event; `None` once forgotten. The row
    /// stays, so that whoever waits for its ticket is answered.
    Said(Arc<(Event, String)>, Option<String>),
}

/// The writes of a [`Store`] turned to deferred, each with its ticket: a number that only grows.
/// A row leaves only after its commit, so a look in the list and then in the log finds it.
#[derive(Default)]
pub struct Deferred {
    list: Mutex<List>,
    more: Condvar,
}

#[derive(Default)]
struct List {
    rows: Vec<(u64, Held)>,
    /// The ticket of the newest row ever pushed.
    ticket: u64,
    gate: Gate,
}

/// Whether the list takes writes. Closed from a failed commit until a write went through, so
/// that a disk that stays full costs one read of the state and not one for each batch.
/// [`Deferred::close`] and [`Deferred::open`] alone move it.
#[derive(Default, Clone, Copy)]
enum Gate {
    #[default]
    Open,
    Closed {
        since: DateTime<Utc>,
    },
}

impl Deferred {
    fn lock(&self) -> MutexGuard<'_, List> {
        self.list.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Pushes `items` as one unit: a batch takes all of them or none.
    /// Rows that stand or fall together go in one unit, a variant of [`Held`] for each kind:
    /// the batch is one transaction.
    fn push(&self, items: impl IntoIterator<Item = Held>) {
        let mut list = self.lock();
        for item in items {
            list.ticket += 1;
            let ticket = list.ticket;
            list.rows.push((ticket, item));
        }
        self.more.notify_one();
    }

    /// The ticket of the newest write ever held, 0 for none.
    pub fn last(&self) -> u64 {
        self.lock().ticket
    }

    /// What waits now, waiting at most `limit` for the first.
    pub fn batch(&self, limit: Duration) -> Vec<(u64, Held)> {
        let list = self.lock();
        let (list, _) = self
            .more
            .wait_timeout_while(list, limit, |l| l.rows.is_empty())
            .unwrap_or_else(|e| e.into_inner());
        list.rows.clone()
    }

    /// Takes out what has a ticket up to `through`: it is committed.
    pub fn take_through(&self, through: u64) -> Vec<Held> {
        let mut list = self.lock();
        let n = list.rows.partition_point(|(t, _)| *t <= through);
        list.rows.drain(..n).map(|(_, held)| held).collect()
    }

    /// A commit failed: forgets all that waits, what came after was checked against it, and
    /// takes no write until [`Deferred::open`].
    pub fn close(&self) {
        let mut list = self.lock();
        list.rows.clear();
        if matches!(list.gate, Gate::Open) {
            list.gate = Gate::Closed { since: Utc::now() };
        }
    }

    pub fn open(&self) {
        self.lock().gate = Gate::Open;
    }

    pub fn closed_since(&self) -> Option<DateTime<Utc>> {
        match self.lock().gate {
            Gate::Open => None,
            Gate::Closed { since } => Some(since),
        }
    }

    /// Forgets the waiting texts of what `which` picks, and returns their ids.
    pub fn forget_said(&self, which: &Said) -> Vec<String> {
        let mut gone = Vec::new();
        for (_, held) in &mut self.lock().rows {
            if let Held::Said(e, text) = held
                && which.picks(&e.1)
                && text.take().is_some()
            {
                gone.push(e.0.id.clone());
            }
        }
        gone
    }

    fn refuse_closed(&self) -> Result<()> {
        if let Some(since) = self.closed_since() {
            anyhow::bail!(
                "the hub cannot write its log since {}: send it again",
                since.to_rfc3339_opts(SecondsFormat::Secs, true)
            );
        }
        Ok(())
    }

    fn events<T>(&self, find: impl FnMut(&Arc<(Event, String)>) -> Option<T>) -> Option<T> {
        let list = self.lock();
        let events = list.rows.iter().filter_map(|(_, h)| match h {
            Held::Event(e) => Some(e),
            Held::Meta(..) | Held::Said(..) => None,
        });
        events.map(find).find(Option::is_some).flatten()
    }
}

fn type_of(e: &Event) -> String {
    match &e.body {
        Body::Known(k) => k.type_name().to_string(),
        Body::Unknown(v) => v["type"].as_str().unwrap_or("?").to_string(),
    }
}

pub struct Store {
    conn: Connection,
    /// `Some`: writes wait in it for [`Store::commit`] on another connection.
    deferred: Option<Arc<Deferred>>,
    /// The tail query. A read-only open migrates nothing, so it cannot name `standing`: it
    /// reads a hub log, which holds no refused rows.
    tail_sql: &'static str,
    /// Where the log lives, so a reader can open its own twin of it (`None` for `memory`).
    path: Option<std::path::PathBuf>,
    /// Reads of the whole log made through this store: a test holds the hub's own at none.
    #[cfg(test)]
    pub scans: std::cell::Cell<u64>,
}

/// The cursor names an event this log does not have (e.g. the hub's log was replaced).
#[derive(Debug)]
pub struct UnknownCursor(pub String);

impl std::fmt::Display for UnknownCursor {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "unknown cursor {}", self.0)
    }
}

impl std::error::Error for UnknownCursor {}

/// Where an event in a host's replica stands with the hub. The hub's own log never leaves
/// `Accepted`. Stored in `events.standing`: NULL, `local` or `refused <status> <why>`.
#[derive(Debug, Clone, PartialEq)]
pub enum Standing {
    /// Written here and spooled: the hub has not judged it.
    Local,
    /// The hub has it.
    Accepted,
    /// The hub refused its replay: out of the log this host folds, until the hub itself sends
    /// the event (`Store::replace_refused`).
    Refused { status: u16, why: String },
}

impl Standing {
    /// The transition table. `None` is a move it does not list.
    pub fn next(self, to: Standing) -> Option<Standing> {
        use Standing::*;
        match (self, &to) {
            (Local, Accepted | Refused { .. }) | (Accepted | Refused { .. }, Accepted) => Some(to),
            _ => None,
        }
    }

    fn column(&self) -> Option<String> {
        match self {
            Standing::Local => Some("local".into()),
            Standing::Accepted => None,
            Standing::Refused { status, why } => Some(format!("refused {status} {why}")),
        }
    }

    fn from_column(c: Option<&str>) -> Standing {
        let Some(c) = c else {
            return Standing::Accepted;
        };
        match c.strip_prefix("refused ") {
            Some(rest) => {
                let (status, why) = rest.split_once(' ').unwrap_or((rest, ""));
                Standing::Refused {
                    status: status.parse().unwrap_or(0),
                    why: why.into(),
                }
            }
            // `local`, or a value a newer binary wrote: both stay non-terminal, so a later hub
            // echo or verdict can still move the row.
            None => Standing::Local,
        }
    }
}

/// Which of what was said (#2509): all that is given has to match.
#[derive(Debug, Clone, Default)]
pub struct Said {
    pub id: Option<String>,
    pub agent: Option<String>,
    /// `2026-01-31`, in UTC.
    pub day: Option<String>,
}

impl Said {
    /// As [`SAID`] does, for an event that is not in the log yet, by its JSON.
    fn picks(&self, json: &str) -> bool {
        let e: serde_json::Value = serde_json::from_str(json).unwrap_or_default();
        let is = |want: &Option<String>, got: Option<&str>| {
            want.as_deref().is_none_or(|w| got == Some(w))
        };
        is(&self.id, e["id"].as_str())
            && is(&self.agent, e["actor"]["id"].as_str())
            && is(&self.day, e["ts"].as_str().and_then(|t| t.get(..10)))
    }
}

/// [`Said`] as SQL over `events e`, its fields bound as `?1` to `?3`.
const SAID: &str = "e.type = 'said.kept'
    AND (?1 IS NULL OR e.id = ?1)
    AND (?2 IS NULL OR json_extract(e.json, '$.actor.id') = ?2)
    AND (?3 IS NULL OR substr(json_extract(e.json, '$.ts'), 1, 10) = ?3)";

/// How long a write waits for another one's lock: SQLite's binding sets this at open.
const BUSY_WAIT: std::time::Duration = std::time::Duration::from_secs(5);

/// Takes the log at `path`, and what SQLite keeps beside it, from everyone but its owner.
fn owner_only(path: &Path) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    for end in ["", "-wal", "-shm"] {
        let mut file = path.as_os_str().to_os_string();
        file.push(end);
        let file = Path::new(&file);
        match std::fs::set_permissions(file, std::fs::Permissions::from_mode(0o600)) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
                return Err(e).with_context(|| format!("make {} private", file.display()));
            }
            _ => {}
        }
    }
    Ok(())
}

impl Store {
    pub fn open(path: &Path) -> Result<Self> {
        Self::open_as(path, cfg!(test))
    }

    fn open_as(path: &Path, test_build: bool) -> Result<Self> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let conn = Connection::open(path).with_context(|| format!("open {}", path.display()))?;
        // It holds what people typed (#2509): before SQLite makes the files beside it, which
        // take its mode.
        owner_only(path)?;
        conn.pragma_update(None, "journal_mode", "WAL")?;
        // An fsync per event is most of the time of a test that writes thousands (#1563), and
        // no test cuts the power. Every other pragma and the WAL stay as shipped.
        if test_build {
            conn.pragma_update(None, "synchronous", "OFF")?;
        }
        let mut s = Self::init(conn)?;
        s.path = Some(path.to_path_buf());
        Ok(s)
    }

    /// Opens an existing log for reading only: no file is created, no table touched.
    pub fn open_readonly(path: &Path) -> Result<Self> {
        let conn = Connection::open_with_flags(path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
            .with_context(|| format!("open {} read-only", path.display()))?;
        conn.busy_timeout(std::time::Duration::from_secs(5))?;
        Ok(Self {
            conn,
            deferred: None,
            tail_sql: Self::HUB_TAIL_SQL,
            path: Some(path.to_path_buf()),
            #[cfg(test)]
            scans: Default::default(),
        })
    }

    /// `open_readonly` of a host's replica, which a host has opened before: a refused row is not
    /// read.
    pub fn open_replica_readonly(path: &Path) -> Result<Self> {
        let mut s = Self::open_readonly(path)?;
        s.tail_sql = Self::TAIL_SQL;
        Ok(s)
    }

    /// One consistent copy of the log at `dest` (must not exist): `VACUUM INTO` reads a single
    /// snapshot even while a writer appends in WAL mode.
    pub fn snapshot_into(&self, dest: &Path) -> Result<()> {
        self.conn
            .execute("VACUUM INTO ?1", params![dest.to_string_lossy()])?;
        // The copy holds what the log holds.
        owner_only(dest)?;
        Ok(())
    }

    #[cfg(test)]
    pub fn memory() -> Result<Self> {
        Self::init(Connection::open_in_memory()?)
    }

    /// The file this store is open on, if it has one.
    pub fn path(&self) -> Option<&Path> {
        self.path.as_deref()
    }

    fn init(conn: Connection) -> Result<Self> {
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS events (
                seq  INTEGER PRIMARY KEY AUTOINCREMENT,
                id   TEXT NOT NULL UNIQUE,
                type TEXT NOT NULL,
                json TEXT NOT NULL,
                at   INTEGER,
                standing TEXT
            );
            CREATE TABLE IF NOT EXISTS meta (key TEXT PRIMARY KEY, value TEXT NOT NULL);
            CREATE TABLE IF NOT EXISTS said (id TEXT PRIMARY KEY, text TEXT NOT NULL);",
        )?;
        for (name, ty) in [("at", "INTEGER"), ("standing", "TEXT")] {
            let has: bool = conn.query_row(
                "SELECT COUNT(*) FROM pragma_table_info('events') WHERE name = ?1",
                [name],
                |r| r.get(0),
            )?;
            if !has {
                conn.execute_batch(&format!("ALTER TABLE events ADD COLUMN {name} {ty}"))?;
            }
        }
        // #1722: a read of a few types out of the whole log. An older binary runs on the file
        // unchanged: SQLite keeps the index for it.
        conn.execute_batch("CREATE INDEX IF NOT EXISTS events_type ON events(type)")?;
        Ok(Self {
            conn,
            deferred: None,
            tail_sql: Self::TAIL_SQL,
            path: None,
            #[cfg(test)]
            scans: Default::default(),
        })
    }

    /// Since when the writes are refused: [`Deferred::close`].
    pub fn closed_since(&self) -> Option<DateTime<Utc>> {
        self.deferred.as_ref()?.closed_since()
    }

    /// Turns `append`, `bulk` and `set_meta` to wait in the list this returns; the looks
    /// (`contains`, `event`, `mentions_*`, `meta`) see what waits, the reads of the log do not.
    pub fn defer(&mut self) -> Arc<Deferred> {
        self.deferred.get_or_insert_default().clone()
    }

    pub fn is_deferred(&self) -> bool {
        self.deferred.is_some()
    }

    /// The events that wait, in order.
    pub fn waiting(&self) -> Vec<Arc<(Event, String)>> {
        let Some(deferred) = &self.deferred else {
            return Vec::new();
        };
        let mut all = Vec::new();
        deferred.events(|e| {
            all.push(e.clone());
            None::<()>
        });
        all
    }

    pub fn waiting_ids(&self) -> HashSet<String> {
        self.waiting().iter().map(|e| e.0.id.clone()).collect()
    }

    fn waits(&self, id: &str) -> bool {
        let found = |d: &Arc<Deferred>| d.events(|e| (e.0.id == id).then_some(()));
        self.deferred.as_ref().and_then(found).is_some()
    }

    /// Writes a batch of the list in one transaction, on this connection.
    pub fn commit(&self, batch: &[(u64, Held)]) -> Result<()> {
        // Dropped without a commit, it rolls back.
        let tx = self.conn.unchecked_transaction()?;
        for (_, held) in batch {
            match held {
                Held::Event(e) => {
                    self.insert(&e.0, Standing::Accepted)?;
                }
                Held::Meta(key, value) => self.set_meta(key, value)?,
                Held::Said(e, Some(text)) => self.keep_text(&e.0.id, text)?,
                Held::Said(_, None) => {}
            }
        }
        tx.commit()?;
        Ok(())
    }

    /// Appends `e` unless an event with its id is already in the log. Returns whether it was new.
    pub fn append(&self, e: &Event) -> Result<bool> {
        let Some(deferred) = &self.deferred else {
            return self.insert(e, Standing::Accepted);
        };
        if self.contains(&e.id)? {
            return Ok(false);
        }
        deferred.refuse_closed()?;
        let json = serde_json::to_string(e)?;
        deferred.push([Held::Event(Arc::new((e.clone(), json)))]);
        Ok(true)
    }

    /// `append` for a batch, in one transaction: all of it is in the log, or none.
    pub fn bulk(&self, events: &[Event]) -> Result<()> {
        if let Some(deferred) = &self.deferred {
            let mut unit = Vec::new();
            for e in events {
                if !self.contains(&e.id)? {
                    let json = serde_json::to_string(e)?;
                    unit.push(Held::Event(Arc::new((e.clone(), json))));
                }
            }
            if !unit.is_empty() {
                deferred.refuse_closed()?;
                deferred.push(unit);
            }
            return Ok(());
        }
        // Dropped without a commit, it rolls back.
        let tx = self.conn.unchecked_transaction()?;
        for e in events {
            self.append(e)?;
        }
        tx.commit()?;
        Ok(())
    }

    /// Appends a `said.kept` and keeps its `text` beside the log (#2509), both or neither.
    pub fn append_said(&self, e: &Event, text: &str) -> Result<bool> {
        if let Some(deferred) = &self.deferred {
            if self.contains(&e.id)? {
                return Ok(false);
            }
            deferred.refuse_closed()?;
            let held = Arc::new((e.clone(), serde_json::to_string(e)?));
            deferred.push([
                Held::Event(held.clone()),
                Held::Said(held, Some(text.into())),
            ]);
            return Ok(true);
        }
        // Dropped without a commit, it rolls back.
        let tx = self.conn.unchecked_transaction()?;
        let new = self.append(e)?;
        if new {
            self.keep_text(&e.id, text)?;
        }
        tx.commit()?;
        Ok(new)
    }

    fn keep_text(&self, id: &str, text: &str) -> Result<()> {
        self.conn.execute(
            "INSERT INTO said (id, text) VALUES (?1, ?2)",
            params![id, text],
        )?;
        Ok(())
    }

    /// What was said on the page of `goal` (#2918), the newest first of each kind, at most `limit`
    /// of each: its `goal.said`, and the tells of `from` whose JSON holds `line`.
    pub fn talk(&self, goal: &str, from: &str, line: &str, limit: usize) -> Result<Vec<Event>> {
        let limit = i64::try_from(limit).unwrap_or(i64::MAX);
        let mut out = Vec::new();
        for (sql, what, by) in [
            (
                "SELECT json FROM events WHERE type = 'goal.said'
                 AND json_extract(json, '$.data.goal') = ?1 AND ?2 = ?2
                 ORDER BY seq DESC LIMIT ?3",
                goal,
                from,
            ),
            (
                "SELECT json FROM events WHERE type = 'msg.sent' AND instr(json, ?1) > 0
                 AND json_extract(json, '$.actor.id') = ?2 ORDER BY seq DESC LIMIT ?3",
                line,
                from,
            ),
        ] {
            let mut stmt = self.conn.prepare_cached(sql)?;
            let rows = stmt.query_map(params![what, by, limit], |r| r.get::<_, String>(0))?;
            for json in rows {
                out.push(serde_json::from_str(&json?)?);
            }
        }
        Ok(out)
    }

    /// The `said.kept` events `which` picks, the oldest first, the newest `limit` of them; each
    /// with its text, `None` when that was forgotten.
    pub fn said(&self, which: &Said, limit: usize) -> Result<Vec<(Event, Option<String>)>> {
        let sql = format!(
            "SELECT e.json, s.text FROM events e LEFT JOIN said s ON s.id = e.id
             WHERE {SAID} ORDER BY e.seq DESC LIMIT ?4"
        );
        let mut stmt = self.conn.prepare(&sql)?;
        let limit = i64::try_from(limit).unwrap_or(i64::MAX);
        let rows = stmt.query_map(params![which.id, which.agent, which.day, limit], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?))
        })?;
        let mut out = Vec::new();
        for row in rows {
            let (json, text) = row?;
            out.push((serde_json::from_str(&json)?, text));
        }
        out.reverse();
        Ok(out)
    }

    /// The newest `limit` records made since `since` that may hold the person's words, the
    /// newest first: what they sent and answered, and what was said in `pane`, with its text.
    /// Found by the ids, which are ULIDs: the hub does nothing else while this runs, and by the
    /// types alone it reads every message of the log (3 s on 1.7 million events, 0.2 s so).
    pub fn persons_records(
        &self,
        pane: &str,
        since: DateTime<Utc>,
        limit: usize,
    ) -> Result<Vec<(Event, Option<String>)>> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT e.json, s.text FROM events e INDEXED BY sqlite_autoindex_events_1
             LEFT JOIN said s ON s.id = e.id
             WHERE e.id >= ?1 AND e.type IN ('msg.sent', 'ask.answered', 'said.kept')
             AND (json_extract(e.json, '$.actor.kind') = 'human'
                  OR e.type = 'said.kept' AND json_extract(e.json, '$.actor.id') = ?2)
             ORDER BY e.seq DESC LIMIT ?3",
        )?;
        let limit = i64::try_from(limit).unwrap_or(i64::MAX);
        let from = since.timestamp_millis().max(0) as u64;
        let from = ulid::Ulid::from_parts(from, 0).to_string();
        let rows = stmt.query_map(params![from, pane, limit], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?))
        })?;
        let mut out = Vec::new();
        for row in rows {
            let (json, text) = row?;
            out.push((serde_json::from_str(&json)?, text));
        }
        Ok(out)
    }

    /// The first `seq` of what arrived at `ms` or later, found by halving: arrivals are in the
    /// order of `seq`, ids are not, as a line may be recorded long after it was typed.
    fn seq_at(&self, ms: i64) -> Result<i64> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT seq, at FROM events WHERE seq >= ?1 AND at IS NOT NULL ORDER BY seq LIMIT 1",
        )?;
        let last: Option<i64> =
            (self.conn).query_row("SELECT max(seq) FROM events", [], |r| r.get(0))?;
        let (mut low, mut high) = (0, last.unwrap_or(0) + 1);
        while low < high {
            let mid = low + (high - low) / 2;
            let found: Option<(i64, i64)> = stmt
                .query_row([mid], |r| Ok((r.get(0)?, r.get(1)?)))
                .optional()?;
            match found {
                Some((seq, at)) if at < ms => low = seq + 1,
                _ => high = mid,
            }
        }
        Ok(low)
    }

    /// What an agent or the fleet wrote that holds all of `words`, made since `since` and before
    /// the record `before`: events of no person, each as its JSON, and the kept replies, each
    /// with its text. Types in `skipped` are not read. `words` stand in JSON as they are.
    pub fn agents_records(
        &self,
        words: [&str; 3],
        since: DateTime<Utc>,
        before: &str,
        skipped: &[&str],
    ) -> Result<Vec<(String, Option<String>)>> {
        // Less an hour, for the clocks of two computers.
        let ms = since.timestamp_millis().max(0);
        let floor = self.seq_at(ms - 3_600_000)?;
        let from = ulid::Ulid::from_parts(ms as u64, 0).to_string();
        let [a, b, c] = words;
        let mut out = Vec::new();
        // The types are walked in their index, so a new one is searched without being named.
        let mut stmt = self.conn.prepare_cached(
            "WITH RECURSIVE t(x) AS (SELECT min(type) FROM events UNION ALL
                 SELECT (SELECT min(type) FROM events WHERE type > t.x) FROM t
                 WHERE x IS NOT NULL)
             SELECT e.json FROM events e INDEXED BY events_type
             WHERE e.type IN (SELECT x FROM t WHERE x IS NOT NULL
                     AND x NOT IN (SELECT value FROM json_each(?7)))
             AND e.seq >= ?1 AND e.id >= ?2 AND e.id < ?3
             AND json_extract(e.json, '$.actor.kind') != 'human'
             AND instr(e.json, ?4) AND instr(e.json, ?5) AND instr(e.json, ?6)",
        )?;
        let skipped = serde_json::to_string(skipped)?;
        let rows = stmt.query_map(params![floor, from, before, a, b, c, skipped], |r| {
            r.get::<_, String>(0)
        })?;
        for json in rows {
            out.push((json?, None));
        }
        let mut stmt = self.conn.prepare_cached(
            "SELECT e.json, s.text FROM events e INDEXED BY events_type
             JOIN said s ON s.id = e.id
             WHERE e.type = 'said.kept' AND e.seq >= ?1 AND e.id >= ?2 AND e.id < ?3
             AND json_extract(e.json, '$.data.speaker') = 'agent'
             AND instr(s.text, ?4) AND instr(s.text, ?5) AND instr(s.text, ?6)",
        )?;
        let rows = stmt.query_map(params![floor, from, before, a, b, c], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
        })?;
        for row in rows {
            let (json, text) = row?;
            out.push((json, Some(text)));
        }
        Ok(out)
    }

    /// Deletes the texts of what `which` picks, and overwrites them in the file; the events
    /// stay. Returns their ids. The pages from before are still in the write-ahead file until
    /// [`Store::clear_wal`] says so, and a copy of the log made before keeps them.
    pub fn forget_said(&self, which: &Said) -> Result<Vec<String>> {
        self.conn.execute_batch("PRAGMA secure_delete = ON")?;
        let sql = format!(
            "DELETE FROM said WHERE id IN (SELECT e.id FROM events e WHERE {SAID}) RETURNING id"
        );
        let mut stmt = self.conn.prepare(&sql)?;
        let gone = stmt.query_map(params![which.id, which.agent, which.day], |r| r.get(0))?;
        Ok(gone.collect::<rusqlite::Result<_>>()?)
    }

    /// Writes the write-ahead file into the log and empties it; `false` when a reader or a
    /// writer stood in the way. It does not wait for them: the caller tries again.
    pub fn clear_wal(&self) -> Result<bool> {
        self.conn.busy_timeout(std::time::Duration::ZERO)?;
        let busy = self
            .conn
            .query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |r| {
                r.get::<_, i64>(0)
            });
        self.conn.busy_timeout(BUSY_WAIT)?;
        Ok(busy? == 0)
    }

    /// `append` for a write that only reached the spool.
    pub fn append_local(&self, e: &Event) -> Result<bool> {
        self.insert(e, Standing::Local)
    }

    /// Moves the event `id` to `to` if the table allows it from where the row stands. Returns
    /// whether the row changed. The write names the source state, so it cannot skip the table.
    /// A refused row is not moved in its place, where no follower would fold it:
    /// `replace_refused` does that.
    pub fn advance(&self, id: &str, to: Standing) -> Result<bool> {
        let Some(old) = self.standing(id)? else {
            return Ok(false);
        };
        let from = Standing::from_column(old.as_deref());
        if matches!(from, Standing::Refused { .. }) {
            return Ok(false);
        }
        let Some(new) = from.clone().next(to) else {
            return Ok(false);
        };
        if new == from {
            return Ok(false);
        }
        let n = self.conn.execute(
            "UPDATE events SET standing = ?3 WHERE id = ?1 AND standing IS ?2",
            params![id, old, new.column()],
        )?;
        Ok(n == 1)
    }

    /// The `standing` column of the event `id`; `None` without such a row.
    fn standing(&self, id: &str) -> Result<Option<Option<String>>> {
        Ok(self
            .conn
            .prepare_cached("SELECT standing FROM events WHERE id = ?1")?
            .query_row([id], |r| r.get(0))
            .optional()?)
    }

    /// Where the event `id` stands; `None` without such a row.
    pub fn standing_of(&self, id: &str) -> Result<Option<Standing>> {
        let row = self.standing(id)?;
        Ok(row.map(|s| Standing::from_column(s.as_deref())))
    }

    pub fn is_refused(&self, id: &str) -> Result<bool> {
        let row = self.standing(id)?;
        Ok(row.is_some_and(|s| {
            matches!(
                Standing::from_column(s.as_deref()),
                Standing::Refused { .. }
            )
        }))
    }

    /// Puts `e`, as the hub's log has it, in the place of the refused row with its id, at the
    /// end of this log, where a follower folds it (#2974). `None`: there is no refused row.
    /// Else whether the two say the same: an id made from tells says nothing of the text.
    pub fn replace_refused(&self, e: &Event) -> Result<Option<bool>> {
        let Some(old) = self.standing(&e.id)? else {
            return Ok(None);
        };
        let from = Standing::from_column(old.as_deref());
        if !matches!(from, Standing::Refused { .. }) {
            return Ok(None);
        }
        let Some(to) = from.next(Standing::Accepted) else {
            return Ok(None);
        };
        let had = self.event(&e.id)?;
        // Dropped without a commit, it rolls back.
        let tx = self.conn.unchecked_transaction()?;
        let gone = self.conn.execute(
            "DELETE FROM events WHERE id = ?1 AND standing IS ?2",
            params![e.id, old],
        )?;
        if gone != 1 || !self.insert(e, to)? {
            return Ok(None);
        }
        tx.commit()?;
        Ok(Some(had.as_ref() == Some(e)))
    }

    fn insert(&self, e: &Event, standing: Standing) -> Result<bool> {
        let ty = type_of(e);
        let n = self.conn.execute(
            "INSERT OR IGNORE INTO events (id, type, json, at, standing)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            params![
                e.id,
                ty,
                serde_json::to_string(e)?,
                chrono::Utc::now().timestamp_millis(),
                standing.column()
            ],
        )?;
        Ok(n == 1)
    }

    /// `after`'s tail and `seq_of`'s cursor lookup are the reads the host's per-tick loops
    /// poll for the log's whole life; a test pins their query plans to index searches.
    const HUB_TAIL_SQL: &str = "SELECT json FROM events WHERE seq > ?1 ORDER BY seq LIMIT ?2";
    const TAIL_SQL: &str = "SELECT json FROM events
        WHERE seq > ?1 AND (standing IS NULL OR standing = 'local') ORDER BY seq LIMIT ?2";
    const CURSOR_SQL: &str = "SELECT seq FROM events WHERE id = ?1";

    /// Gives `each`, in log order: every event of `types` that arrived before `from_ms` (unix
    /// ms), then every event after those, each with its arrival time (`None` where unknown).
    /// No other row is parsed, and one row at a time is held.
    ///
    /// The cut is by arrival, not by id: a host derives some ids from an older time, and a
    /// spooled event keeps its old one. Arrival rises with `seq`. A row with no arrival time
    /// (older than the column) is skipped only when a later row arrived before `from_ms`.
    pub fn arrived_from(
        &self,
        from_ms: i64,
        types: &[&str],
        mut each: impl FnMut(Event, Option<i64>),
    ) -> Result<()> {
        let cut = self.last_before(from_ms)?;
        for (seq, e) in self.of_types(types, 0, "", usize::MAX)? {
            if seq <= cut {
                each(e, None);
            }
        }
        let mut stmt = self
            .conn
            .prepare_cached("SELECT json, at FROM events WHERE seq > ?1 ORDER BY seq")?;
        let mut rows = stmt.query([cut])?;
        while let Some(r) = rows.next()? {
            let json = r.get_ref(0)?.as_str()?;
            each(serde_json::from_str(json)?, r.get(1)?);
        }
        Ok(())
    }

    /// The first row with an arrival time from `seq` on.
    const TIMED_SQL: &str =
        "SELECT seq, at FROM events WHERE seq >= ?1 AND at IS NOT NULL ORDER BY seq LIMIT 1";

    /// The position of the last row that arrived before `from_ms`, 0 for none: a binary search
    /// on `seq`, for `at` has no index.
    fn last_before(&self, from_ms: i64) -> Result<i64> {
        let mut timed = self.conn.prepare_cached(Self::TIMED_SQL)?;
        let (mut low, mut high): (i64, i64) =
            self.conn
                .query_row("SELECT 0, COALESCE(MAX(seq), 0) FROM events", [], |r| {
                    Ok((r.get(0)?, r.get(1)?))
                })?;
        while low < high {
            let mid = low + (high - low + 1) / 2;
            let found: Option<(i64, i64)> = timed
                .query_row([mid], |r| Ok((r.get(0)?, r.get(1)?)))
                .optional()?;
            match found {
                Some((seq, at)) if at < from_ms => low = seq,
                _ => high = mid - 1,
            }
        }
        Ok(low)
    }

    pub fn bytes(&self) -> Result<u64> {
        Ok(self.conn.query_row(
            "SELECT page_count * page_size FROM pragma_page_count(), pragma_page_size()",
            [],
            |r| r.get(0),
        )?)
    }

    pub fn contains(&self, id: &str) -> Result<bool> {
        Ok(self.waits(id) || self.seq_of(id)?.is_some())
    }

    /// When this log took the event `id`, by this machine's clock. None: it has none of that id
    /// on disk, or took it before it kept the time.
    pub fn arrived(&self, id: &str) -> Result<Option<DateTime<Utc>>> {
        let at: Option<Option<i64>> = self
            .conn
            .prepare_cached("SELECT at FROM events WHERE id = ?1")?
            .query_row([id], |r| r.get(0))
            .optional()?;
        Ok(at.flatten().and_then(DateTime::from_timestamp_millis))
    }

    /// The logged event `id`.
    pub fn event(&self, id: &str) -> Result<Option<Event>> {
        let found = |d: &Arc<Deferred>| d.events(|e| (e.0.id == id).then(|| e.0.clone()));
        if let Some(e) = self.deferred.as_ref().and_then(found) {
            return Ok(Some(e));
        }
        let json: Option<String> = self
            .conn
            .prepare_cached("SELECT json FROM events WHERE id = ?1")?
            .query_row([id], |r| r.get(0))
            .optional()?;
        Ok(json.map(|j| serde_json::from_str(&j)).transpose()?)
    }

    /// Whether an event after position `after` (0: any) holds `value` as a whole JSON string
    /// (an id in any field). `ty`: only events of that type, found by the type index; `None`
    /// reads every row after `after`. All that waits for its commit is looked at, whatever
    /// `after` is. Under the hub's lock only the rows appended since a
    /// search made outside it (`hub::Searched`).
    pub fn mentions_after(&self, value: &str, ty: Option<&str>, after: i64) -> Result<bool> {
        #[cfg(test)]
        if after == 0 {
            self.scans.set(self.scans.get() + 1);
        }
        let quoted = serde_json::to_string(value)?;
        let found = |d: &Arc<Deferred>| {
            d.events(|e| {
                let of_type = ty.is_none_or(|ty| type_of(&e.0) == ty);
                (of_type && e.1.contains(&quoted)).then_some(())
            })
        };
        if self.deferred.as_ref().and_then(found).is_some() {
            return Ok(true);
        }
        Ok(match ty {
            Some(ty) => self
                .conn
                .prepare_cached(Self::TYPE_MENTIONS_SQL)?
                .exists(params![quoted, after, ty])?,
            None => self
                .conn
                .prepare_cached(
                    "SELECT 1 FROM events WHERE seq > ?2 AND instr(json, ?1) > 0 LIMIT 1",
                )?
                .exists(params![quoted, after])?,
        })
    }

    const TYPE_MENTIONS_SQL: &str =
        "SELECT 1 FROM events WHERE type = ?3 AND seq > ?2 AND instr(json, ?1) > 0 LIMIT 1";

    /// The position of the newest event, 0 for an empty log.
    pub fn last_seq(&self) -> Result<i64> {
        Ok(self
            .conn
            .query_row("SELECT COALESCE(MAX(seq), 0) FROM events", [], |r| r.get(0))?)
    }

    /// As `mentions_after`, of the newest `newest` events only.
    pub fn mentions_newest(&self, value: &str, newest: u32) -> Result<bool> {
        let quoted = serde_json::to_string(value)?;
        let found = |d: &Arc<Deferred>| d.events(|e| e.1.contains(&quoted).then_some(()));
        if self.deferred.as_ref().and_then(found).is_some() {
            return Ok(true);
        }
        let sql = "SELECT 1 FROM (SELECT json FROM events ORDER BY seq DESC LIMIT ?2) \
                   WHERE instr(json, ?1) > 0 LIMIT 1";
        let mut stmt = self.conn.prepare_cached(sql)?;
        Ok(stmt.exists(params![quoted, newest])?)
    }

    /// Events in log order after the event `after` (from the start when `None`).
    /// The cursor is an id, but ordering is by arrival, so a late-replayed old ULID is not skipped.
    pub fn after(&self, after: Option<&str>, limit: usize) -> Result<Vec<Event>> {
        let from = match after {
            None => 0,
            Some(id) => match self.seq_of(id)? {
                Some(seq) => seq,
                // Read from the state ahead of its commit: nothing stands after it yet.
                None if self.waits(id) => return Ok(Vec::new()),
                None => return Err(UnknownCursor(id.to_string()).into()),
            },
        };
        let mut stmt = self.conn.prepare_cached(self.tail_sql)?;
        let rows = stmt.query_map(params![from, limit as i64], |r| r.get::<_, String>(0))?;
        rows.map(|json| Ok(serde_json::from_str(&json?)?)).collect()
    }

    /// The events whose id is `min_id` or later, in log order: a ULID is its millisecond time
    /// first, so a window of the log is one index range, not the whole table.
    pub fn since_id(&self, min_id: &str) -> Result<Vec<Event>> {
        let mut stmt = self
            .conn
            .prepare_cached("SELECT json FROM events WHERE id >= ?1 ORDER BY seq")?;
        let rows = stmt.query_map([min_id], |r| r.get::<_, String>(0))?;
        rows.map(|json| Ok(serde_json::from_str(&json?)?)).collect()
    }

    /// Up to `limit` events of `types` that stand after position `seq` and have an id of
    /// `min_id` or later, each with its position, in log order. `events_type` finds them; a
    /// file without it (read-only, never written by this binary) gives the same answer slower.
    pub fn of_types(
        &self,
        types: &[&str],
        seq: i64,
        min_id: &str,
        limit: usize,
    ) -> Result<Vec<(i64, Event)>> {
        if types.is_empty() {
            return Ok(Vec::new());
        }
        let marks = vec!["?"; types.len()].join(",");
        // `+id`: else the window's lower bound picks the id index, and every type in it is read.
        let sql = format!(
            "SELECT seq, json FROM events WHERE type IN ({marks}) AND seq > ? AND +id >= ? \
             ORDER BY seq LIMIT ?"
        );
        let mut stmt = self.conn.prepare_cached(&sql)?;
        let limit = i64::try_from(limit).unwrap_or(i64::MAX);
        let mut args: Vec<&dyn rusqlite::ToSql> = types.iter().map(|t| t as _).collect();
        args.extend([&seq as &dyn rusqlite::ToSql, &min_id, &limit]);
        let args = rusqlite::params_from_iter(args);
        let rows = stmt.query_map(args, |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)))?;
        rows.map(|row| {
            let (seq, json) = row?;
            Ok((seq, serde_json::from_str(&json)?))
        })
        .collect()
    }

    /// The journal's lines (#2656) that `sought` asks for, the newest first, at most `limit`.
    // Its command comes with the writers, a release after this reader.
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn journal(&self, sought: &JournalSought, limit: usize) -> Result<Vec<Event>> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT json FROM events WHERE type = 'journal.noted' ORDER BY seq DESC",
        )?;
        let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
        let mut out = Vec::new();
        for json in rows {
            if out.len() >= limit {
                break;
            }
            let e: Event = serde_json::from_str(&json?)?;
            if sought.holds(&e) {
                out.push(e);
            }
        }
        Ok(out)
    }

    /// The position of the event `id`, for `of_types`; `None` for no cursor.
    pub fn position(&self, id: Option<&str>) -> Result<i64> {
        match id {
            None => Ok(0),
            Some(id) => match self.seq_of(id)? {
                Some(seq) => Ok(seq),
                None if self.waits(id) => Ok(i64::MAX),
                None => Err(UnknownCursor(id.to_string()).into()),
            },
        }
    }

    pub fn all(&self) -> Result<Vec<Event>> {
        self.after(None, usize::MAX >> 1)
    }

    /// Counts the rows: a whole index is read. The hub keeps its own count (`Hub::events`).
    pub fn len(&self) -> Result<u64> {
        #[cfg(test)]
        self.scans.set(self.scans.get() + 1);
        Ok(self
            .conn
            .query_row("SELECT COUNT(*) FROM events", [], |r| r.get(0))?)
    }

    pub fn meta(&self, key: &str) -> Result<Option<String>> {
        if let Some(deferred) = &self.deferred {
            let list = deferred.lock();
            let waiting = list.rows.iter().rev().find_map(|(_, h)| match h {
                Held::Meta(k, v) if k == key => Some(v.clone()),
                _ => None,
            });
            if waiting.is_some() {
                return Ok(waiting);
            }
        }
        Ok(self
            .conn
            .query_row("SELECT value FROM meta WHERE key = ?1", [key], |r| r.get(0))
            .optional()?)
    }

    pub fn set_meta(&self, key: &str, value: &str) -> Result<()> {
        if let Some(deferred) = &self.deferred {
            deferred.refuse_closed()?;
            deferred.push([Held::Meta(key.into(), value.into())]);
            return Ok(());
        }
        self.conn.execute(
            "INSERT INTO meta (key, value) VALUES (?1, ?2) ON CONFLICT(key) DO UPDATE SET value = ?2",
            params![key, value],
        )?;
        Ok(())
    }

    /// Where in the log the event `id` stands.
    pub fn seq_of(&self, id: &str) -> Result<Option<i64>> {
        Ok(self
            .conn
            .query_row(Self::CURSOR_SQL, [id], |r| r.get(0))
            .optional()?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::event::*;

    fn ev(n: u32) -> Event {
        Envelope::new(
            Actor {
                kind: ActorKind::Agent,
                id: "agent:h/s/a".into(),
            },
            "p",
            Known::TaskCreated(TaskCreated {
                title: format!("t{n}"),
                url: None,
            }),
        )
        .task(format!("task:p/{n}"))
        .into_event()
    }

    fn refused() -> Standing {
        Standing::Refused {
            status: 409,
            why: "a tightened rule".into(),
        }
    }

    /// #1722: the read by types finds its events through the index, keeps log order and the
    /// cursor, and reads a file that has no index.
    /// #3306: where the search for what arrived since a time begins.
    #[test]
    fn the_first_seq_of_an_arrival_is_found_by_halving() {
        let s = Store::memory().unwrap();
        assert_eq!(s.seq_at(0).unwrap(), 0);
        for i in 1..=9 {
            s.append(&ev(i)).unwrap();
            let at = "UPDATE events SET at = ?1 WHERE seq = ?2";
            s.conn.execute(at, params![i * 100, i]).unwrap();
        }
        for (ms, first) in [(0, 1), (100, 1), (101, 2), (500, 5), (900, 9)] {
            let got = s.seq_at(ms).unwrap();
            assert!(got <= first && got > first - 2, "{ms}: {got}");
        }
        assert_eq!(s.seq_at(901).unwrap(), 10);
    }

    #[test]
    fn of_types_reads_those_types_after_a_position_in_log_order() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("hub.db");
        let s = Store::open(&path).unwrap();
        let ev = |n: u32, ty: &str| -> Event {
            serde_json::from_value(serde_json::json!({
                "id": format!("01J0000000000000000000000{n}"), "v": 1,
                "ts": "2026-03-02T10:00:00Z", "actor": {"kind": "host", "id": "host:h"},
                "project": "p", "type": ty, "data": {}
            }))
            .unwrap()
        };
        for (n, ty) in [(1, "a.b"), (2, "c.d"), (3, "e.f"), (4, "a.b")] {
            s.append(&ev(n, ty)).unwrap();
        }
        let ids = |got: Vec<(i64, Event)>| -> Vec<String> {
            got.into_iter()
                .map(|(_, e)| e.id[25..].to_string())
                .collect()
        };
        let read = |s: &Store, seq, min: &str, limit| {
            ids(s.of_types(&["a.b", "c.d"], seq, min, limit).unwrap())
        };
        assert_eq!(read(&s, 0, "", 10), ["1", "2", "4"]);
        assert_eq!(read(&s, 0, "", 2), ["1", "2"]);
        let after = s.position(Some(&ev(2, "c.d").id)).unwrap();
        assert_eq!(read(&s, after, "", 10), ["4"]);
        assert_eq!(read(&s, 0, &ev(2, "c.d").id, 10), ["2", "4"]);
        assert!(s.position(Some("01UNKNOWN")).is_err());
        assert!(s.of_types(&[], 0, "", 10).unwrap().is_empty());
        let plan: String = s
            .conn
            .query_row(
                "EXPLAIN QUERY PLAN SELECT json FROM events WHERE type IN ('a.b') AND seq > 0 AND +id >= '' ORDER BY seq",
                [],
                |r| r.get(3),
            )
            .unwrap();
        assert!(plan.contains("events_type"), "{plan}");
        s.conn.execute_batch("DROP INDEX events_type").unwrap();
        let ro = Store::open_readonly(&path).unwrap();
        assert_eq!(read(&ro, 0, "", 10), ["1", "2", "4"]);
    }

    /// #1563: only a test build may skip the fsync. The product's log is opened with SQLite's
    /// full sync, 2.
    #[test]
    fn the_products_log_is_opened_with_full_sync() {
        let dir = tempfile::tempdir().unwrap();
        for (test_build, want) in [(false, 2), (true, 0)] {
            let store = Store::open_as(&dir.path().join(format!("{want}.db")), test_build).unwrap();
            let sync: i64 = store
                .conn
                .query_row("PRAGMA synchronous", [], |r| r.get(0))
                .unwrap();
            assert_eq!(sync, want, "test_build: {test_build}");
        }
    }

    #[test]
    fn standing_moves_only_as_the_table_says() {
        use Standing::{Accepted, Local};
        let all = [Local, Accepted, refused()];
        let legal = [
            (Local, Accepted),
            (Local, refused()),
            (Accepted, Accepted),
            (refused(), Accepted),
        ];
        for from in &all {
            for to in &all {
                let want = legal
                    .contains(&(from.clone(), to.clone()))
                    .then(|| to.clone());
                assert_eq!(from.clone().next(to.clone()), want, "{from:?} -> {to:?}");
            }
        }
    }

    #[test]
    fn an_unknown_standing_is_not_terminal() {
        let s = Store::memory().unwrap();
        let e = ev(1);
        s.append_local(&e).unwrap();
        s.conn
            .execute(
                "UPDATE events SET standing = 'held from a newer binary'",
                [],
            )
            .unwrap();
        assert!(s.advance(&e.id, Standing::Accepted).unwrap());
        assert_eq!(s.all().unwrap(), vec![e]);
    }

    #[test]
    fn a_refused_row_leaves_the_log_but_stays_a_cursor() {
        let s = Store::memory().unwrap();
        let (a, b, c) = (ev(1), ev(2), ev(3));
        s.append(&a).unwrap();
        assert!(s.append_local(&b).unwrap());
        s.append(&c).unwrap();
        assert_eq!(s.all().unwrap().len(), 3, "a local row is part of the log");
        assert!(s.advance(&b.id, refused()).unwrap());
        assert_eq!(s.all().unwrap(), vec![a.clone(), c.clone()]);
        assert_eq!(s.after(Some(&b.id), 10).unwrap(), vec![c.clone()]);
        assert!(!s.advance(&b.id, refused()).unwrap(), "already refused");
        assert!(
            !s.advance(&b.id, Standing::Accepted).unwrap(),
            "not in its place"
        );
        assert!(!s.advance(&a.id, refused()).unwrap(), "the hub has it");
        assert!(!s.advance("nope", refused()).unwrap(), "no such row");
    }

    /// #2974: what the hub's log sends takes the place of a refused row, at the end; nothing
    /// else does, and it is not refused again.
    #[test]
    fn only_the_hubs_event_replaces_a_refused_row() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("replica.db");
        let s = Store::open(&path).unwrap();
        let (a, b, c) = (ev(1), ev(2), ev(3));
        s.append(&a).unwrap();
        s.append_local(&b).unwrap();
        assert_eq!(s.replace_refused(&b).unwrap(), None, "a local row");
        s.advance(&b.id, refused()).unwrap();
        s.append(&c).unwrap();
        assert!(!s.append_local(&b).unwrap() && !s.append(&b).unwrap());
        assert!(
            s.is_refused(&b.id).unwrap(),
            "a local rewrite changes nothing"
        );
        let mut hubs = b.clone();
        hubs.ts += chrono::Duration::seconds(1);
        assert_eq!(s.replace_refused(&hubs).unwrap(), Some(false));
        assert_eq!(s.after(Some(&c.id), 10).unwrap(), vec![hubs.clone()]);
        assert_eq!(s.replace_refused(&b).unwrap(), None, "once");
        assert!(!s.advance(&b.id, refused()).unwrap(), "the old verdict");
        drop(s);
        let s = Store::open(&path).unwrap();
        assert_eq!(s.all().unwrap(), vec![a, c, hubs]);
    }

    #[test]
    fn an_accepted_local_row_cannot_be_refused_by_a_late_verdict() {
        let s = Store::memory().unwrap();
        let e = ev(1);
        s.append_local(&e).unwrap();
        assert!(s.advance(&e.id, Standing::Accepted).unwrap());
        assert!(!s.advance(&e.id, refused()).unwrap());
        assert_eq!(s.all().unwrap(), vec![e]);
    }

    /// Rollback both ways: a log from before `standing` reads and migrates, and the insert an
    /// older binary makes still works on the migrated log.
    #[test]
    fn old_and_new_binaries_share_one_log() {
        const OLD_INSERT: &str =
            "INSERT OR IGNORE INTO events (id, type, json, at) VALUES (?1, 't', ?2, 0)";
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("replica.db");
        let (old, later) = (ev(1), ev(2));
        let conn = Connection::open(&db).unwrap();
        conn.execute_batch(
            "CREATE TABLE events (seq INTEGER PRIMARY KEY AUTOINCREMENT, id TEXT NOT NULL UNIQUE,
                 type TEXT NOT NULL, json TEXT NOT NULL, at INTEGER)",
        )
        .unwrap();
        let insert = |e: &Event| {
            conn.execute(OLD_INSERT, params![e.id, serde_json::to_string(e).unwrap()])
                .unwrap()
        };
        insert(&old);
        let read_only = Store::open_readonly(&db).unwrap().all().unwrap();
        assert_eq!(read_only, vec![old.clone()]);
        let new = Store::open(&db).unwrap();
        insert(&later);
        assert_eq!(new.all().unwrap(), vec![old.clone(), later]);
        assert!(!new.advance(&old.id, refused()).unwrap(), "accepted");
    }

    #[test]
    fn append_is_idempotent_on_id() {
        let s = Store::memory().unwrap();
        let e = ev(1);
        assert!(s.append(&e).unwrap());
        assert!(!s.append(&e).unwrap(), "replay of the same id is a no-op");
        assert!(!s.append(&e).unwrap());
        assert_eq!(s.len().unwrap(), 1);
        assert_eq!(s.all().unwrap(), vec![e]);
    }

    #[test]
    fn cursor_follows_arrival_not_ulid_order() {
        let s = Store::memory().unwrap();
        let old = ev(0); // older ULID, arrives last (a replayed spool)
        let (a, b) = (ev(1), ev(2));
        for e in [&a, &b, &old] {
            s.append(e).unwrap();
        }
        let ids = |v: Vec<Event>| v.into_iter().map(|e| e.id).collect::<Vec<_>>();
        assert_eq!(
            ids(s.after(Some(&a.id), 10).unwrap()),
            vec![b.id.clone(), old.id.clone()]
        );
        assert_eq!(ids(s.after(Some(&b.id), 10).unwrap()), vec![old.id.clone()]);
        assert!(s.after(Some(&old.id), 10).unwrap().is_empty());
        assert!(s.after(Some("01UNKNOWN"), 10).is_err());
        assert_eq!(s.after(None, 2).unwrap().len(), 2);
    }

    #[test]
    fn unknown_types_survive_the_store() {
        let s = Store::memory().unwrap();
        let mut v = serde_json::to_value(ev(1)).unwrap();
        v["type"] = "res.lease".into();
        let e: Event = serde_json::from_value(v.clone()).unwrap();
        s.append(&e).unwrap();
        assert_eq!(serde_json::to_value(&s.all().unwrap()[0]).unwrap(), v);
    }

    #[test]
    fn a_log_from_before_arrival_times_still_opens() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("hub.db");
        Connection::open(&db)
            .unwrap()
            .execute_batch(
                "CREATE TABLE events (seq INTEGER PRIMARY KEY AUTOINCREMENT, id TEXT NOT NULL UNIQUE,
                 type TEXT NOT NULL, json TEXT NOT NULL);",
            )
            .unwrap();
        let s = Store::open(&db).unwrap();
        s.append(&ev(1)).unwrap();
        let mut arrival = None;
        s.arrived_from(0, &[], |_, at| arrival = at).unwrap();
        assert!(arrival.is_some());
        assert_eq!(
            s.arrived(&s.all().unwrap()[0].id).unwrap(),
            arrival.and_then(DateTime::from_timestamp_millis)
        );
        assert_eq!(s.arrived("nobody").unwrap(), None);
        assert!(Store::open(&db).is_ok(), "the column is added once");
    }

    /// The host's per-tick replica reads are `after`'s tail and the `seq_of` lookup behind
    /// its cursor: both must stay indexed SEARCHes — a SCAN of the events table here is the
    /// re-read-the-whole-log regression.
    #[test]
    fn the_tail_read_never_scans_events() {
        let s = Store::memory().unwrap();
        s.append(&ev(1)).unwrap();
        for (sql, args) in [
            (Store::TAIL_SQL, params![0, i64::MAX]),
            (Store::CURSOR_SQL, params![""]),
            (Store::TIMED_SQL, params![1]),
            (Store::TYPE_MENTIONS_SQL, params!["", 0, "msg.sent"]),
        ] {
            let detail: Vec<String> = s
                .conn
                .prepare(&format!("EXPLAIN QUERY PLAN {sql}"))
                .unwrap()
                .query_map(args, |r| r.get::<_, String>(3))
                .unwrap()
                .collect::<std::result::Result<_, _>>()
                .unwrap();
            assert!(
                detail.iter().all(|d| !d.starts_with("SCAN events")),
                "{sql}: {detail:?}"
            );
        }
    }

    /// #2339: a read from a time parses only what arrived since, plus the asked types; a row
    /// with no arrival time is not lost.
    #[test]
    fn arrived_from_reads_the_tail_and_the_asked_types_before_it() {
        let s = Store::memory().unwrap();
        // Arrival per row; 0 is a row from before the column.
        let at = [0, 0, 100, 200, 0, 300, 400, 0, 500];
        for (i, at) in at.iter().enumerate() {
            s.append(&ev(i as u32)).unwrap();
            let at = (*at > 0).then_some(*at);
            s.conn
                .execute(
                    "UPDATE events SET at = ?1 WHERE seq = ?2",
                    params![at, i as i64 + 1],
                )
                .unwrap();
        }
        let read = |from: i64, types: &[&str]| {
            let mut got = Vec::new();
            s.arrived_from(from, types, |e, _| got.push(e.task.unwrap()))
                .unwrap();
            got
        };
        let tasks =
            |ns: std::ops::Range<u32>| ns.map(|n| format!("task:p/{n}")).collect::<Vec<_>>();
        assert_eq!(read(0, &[]), tasks(0..9), "nothing arrived before 0");
        assert_eq!(read(100, &[]), tasks(0..9), "the untimed rows stay");
        assert_eq!(
            read(300, &[]),
            tasks(4..9),
            "an untimed row after the cut stays"
        );
        assert_eq!(read(301, &[]), tasks(6..9));
        assert_eq!(read(501, &[]), tasks(9..9));

        // A row before the cut that is not of an asked type is never parsed.
        s.conn
            .execute(
                "UPDATE events SET json = 'no json', type = 'x' WHERE seq = 4",
                [],
            )
            .unwrap();
        assert_eq!(
            read(301, &["task.created"])[..3],
            ["task:p/0", "task:p/1", "task:p/2"]
        );
        assert_eq!(read(301, &["task.created"]).len(), 8);
    }

    #[test]
    fn meta_roundtrip() {
        let s = Store::memory().unwrap();
        assert_eq!(s.meta("cursor").unwrap(), None);
        s.set_meta("cursor", "a").unwrap();
        s.set_meta("cursor", "b").unwrap();
        assert_eq!(s.meta("cursor").unwrap().as_deref(), Some("b"));
    }

    #[test]
    fn the_journal_is_read_newest_first_by_day_author_task_and_goal() {
        let s = Store::memory().unwrap();
        let ev = |n: u32, day: &str, who: &str, task: &str, goal: &str| -> Event {
            serde_json::from_value(serde_json::json!({
                "id": format!("01J0000000000000000000000{n}"), "v": 1,
                "ts": format!("{day}T23:00:00Z"), "actor": {"kind": "agent", "id": who},
                "project": "p", "task": task, "type": "journal.noted",
                "data": {"text": format!("line {n}"), "goal": goal}
            }))
            .unwrap()
        };
        let (a, b) = ("agent:h/s/a", "agent:h/s/b");
        for e in [
            ev(1, "2026-03-01", a, "task:p/1", "goal:x"),
            ev(2, "2026-03-02", b, "task:p/1", "goal:y"),
            ev(3, "2026-03-02", a, "task:p/2", "goal:x"),
        ] {
            s.append(&e).unwrap();
        }
        let read = |sought: JournalSought, limit| -> Vec<String> {
            let got = s.journal(&sought, limit).unwrap();
            got.iter().map(|e| e.id[25..].to_string()).collect()
        };
        let any = JournalSought::default;
        assert_eq!(read(any(), 10), ["3", "2", "1"]);
        assert_eq!(read(any(), 2), ["3", "2"]);
        let day = chrono::NaiveDate::from_ymd_opt(2026, 3, 2);
        assert_eq!(read(JournalSought { day, ..any() }, 10), ["3", "2"]);
        let author = Some(a);
        assert_eq!(read(JournalSought { author, ..any() }, 10), ["3", "1"]);
        let task = Some("task:p/1");
        assert_eq!(read(JournalSought { task, ..any() }, 10), ["2", "1"]);
        let goal = Some("goal:x");
        assert_eq!(read(JournalSought { goal, ..any() }, 10), ["3", "1"]);
    }
}
