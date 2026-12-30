//! What the Claude and Codex sessions of this host spent (#1721), counted from their own files
//! (`codex.rs` reads Codex's) into a
//! ledger in the host's data dir, `tokens.db`. Only counts, model and effort names are kept or
//! sent: no transcript text.
//!
//! - One row per answer, keyed by the answer's id: the lines that repeat an answer, and a copy
//!   of it in another session's file, count nothing more.
//! - An answer is given to an agent and a task once, by its session and its own time, and stays
//!   there: a report's total can then only grow. A session the log never named is its agent's
//!   when it lies in the folder of a tree the fleet spawned that agent into.
//! - What could not be read, or what a program does not tell, is a row with a `gap` and no
//!   counts, so the total it belongs to says it is partial.

use std::collections::{BTreeMap, BTreeSet};
use std::io::{BufRead, BufReader, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use anyhow::Result;
use chrono::{DateTime, Utc};
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::Value;

use crate::event::{Body, Event, Known, ModelTokens, TaskState, TokenGap, TokensUsed};
use crate::prices::Table;
use crate::program::{Program, TokenLog};
use crate::state::State;
use crate::store::Store;

/// Answers older than this are neither read nor kept: the state holds no more days.
const KEEP_DAYS: i64 = crate::state::TOKEN_DAYS as i64;
/// A running agent's total goes out at most this often.
const EVERY: chrono::Duration = chrono::Duration::hours(1);
/// An answer this fresh is not given to a task yet: the event that moved the agent to another
/// task may still be on its way here.
const SETTLE: chrono::Duration = chrono::Duration::minutes(2);
/// How long a delete waits for the count of the folder it takes.
const BEFORE_DELETE: Duration = Duration::from_secs(20);
/// How long one wait for a locked ledger lasts: in a pass, and before a delete, which has its
/// own limit for the whole folder.
const BUSY: Duration = Duration::from_secs(10);
const BUSY_BEFORE_DELETE: Duration = Duration::from_secs(1);
/// How much of a delete's count is one commit, and the pause before the next.
const BATCH: Duration = Duration::from_secs(1);
const BETWEEN_BATCHES: Duration = Duration::from_millis(100);

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS files (path TEXT PRIMARY KEY, offset INTEGER NOT NULL);
CREATE TABLE IF NOT EXISTS answers (
    id TEXT PRIMARY KEY, session TEXT, at INTEGER NOT NULL, model TEXT, effort TEXT,
    input INTEGER, cache_write INTEGER, cache_read INTEGER, output INTEGER,
    gap TEXT, agent TEXT, task TEXT, project TEXT,
    billed INTEGER, long INTEGER, off TEXT, prompt INTEGER);
CREATE INDEX IF NOT EXISTS answers_free ON answers (at) WHERE agent IS NULL;
CREATE INDEX IF NOT EXISTS answers_key ON answers (agent, task, at);
CREATE INDEX IF NOT EXISTS answers_unread ON answers (session) WHERE gap = 'unread';
CREATE INDEX IF NOT EXISTS answers_unfound ON answers (agent) WHERE gap = 'unfound';
CREATE TABLE IF NOT EXISTS sessions (session TEXT PRIMARY KEY, agent TEXT NOT NULL, project TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS holds (
    event TEXT PRIMARY KEY, agent TEXT NOT NULL, task TEXT NOT NULL, project TEXT NOT NULL,
    since INTEGER NOT NULL, until INTEGER);
CREATE INDEX IF NOT EXISTS holds_agent ON holds (agent, since);
CREATE TABLE IF NOT EXISTS trees (
    event TEXT PRIMARY KEY, agent TEXT NOT NULL, project TEXT NOT NULL, folder TEXT,
    since INTEGER NOT NULL);
CREATE INDEX IF NOT EXISTS trees_folder ON trees (folder, since);
CREATE TABLE IF NOT EXISTS renames (event TEXT PRIMARY KEY);
CREATE TABLE IF NOT EXISTS rollouts (
    path TEXT PRIMARY KEY, started INTEGER, forked INTEGER NOT NULL, model TEXT, effort TEXT,
    input INTEGER NOT NULL, cached INTEGER NOT NULL, written INTEGER NOT NULL, output INTEGER NOT NULL);
CREATE TABLE IF NOT EXISTS rollout_tiers (path TEXT PRIMARY KEY, tier TEXT, upto INTEGER NOT NULL);
CREATE TABLE IF NOT EXISTS folders (session TEXT PRIMARY KEY, folder TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS kinds (agent TEXT PRIMARY KEY, kind TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS dirty (agent TEXT, task TEXT, day TEXT, PRIMARY KEY (agent, task, day));
CREATE TABLE IF NOT EXISTS sent (
    agent TEXT, task TEXT, day TEXT, at INTEGER NOT NULL, body TEXT NOT NULL,
    PRIMARY KEY (agent, task, day));
CREATE TABLE IF NOT EXISTS meta (key TEXT PRIMARY KEY, value TEXT NOT NULL);
CREATE TRIGGER IF NOT EXISTS new_answer AFTER INSERT ON answers WHEN NEW.agent IS NOT NULL BEGIN
    INSERT OR IGNORE INTO dirty VALUES (NEW.agent, NEW.task, date(NEW.at / 1000, 'unixepoch'));
END;
CREATE TRIGGER IF NOT EXISTS changed_answer AFTER UPDATE ON answers WHEN NEW.agent IS NOT NULL BEGIN
    INSERT OR IGNORE INTO dirty VALUES (NEW.agent, NEW.task, date(NEW.at / 1000, 'unixepoch'));
END;
";

/// A total to report, and the project its event goes under.
#[derive(Debug, Clone, PartialEq)]
pub struct Report {
    pub project: String,
    pub task: Option<String>,
    pub used: TokensUsed,
}

/// One transcript and the session it is counted to.
struct Transcript {
    path: PathBuf,
    session: String,
    /// The name of its directory under `projects`; empty for a rollout, whose first line says.
    folder: String,
    /// A Codex rollout, not a claude transcript.
    rollout: bool,
}

/// Why a transcript was not read. Only the file's own fault leaves a gap; a ledger that is
/// busy or broken is tried again.
enum Unread {
    File(std::io::Error),
    Ledger(anyhow::Error),
}

impl From<rusqlite::Error> for Unread {
    fn from(e: rusqlite::Error) -> Self {
        Self::Ledger(e.into())
    }
}

/// A model or effort name as it may leave the machine: short and plain, never prose.
fn label(v: &Value) -> Option<String> {
    let s = v.as_str()?;
    (!s.is_empty()
        && s.len() <= 64
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || "-_.:/[]@".contains(c)))
    .then(|| s.to_string())
}

/// The transcripts under a claude `projects` dir's folder: `<session>.jsonl`, and what lies
/// under `<session>/subagents/`. Nothing else is read: a saved tool result is not a transcript.
fn in_folder(folder: &Path, out: &mut Vec<Transcript>) {
    let jsonl = |p: &Path| p.extension().is_some_and(|x| x == "jsonl");
    let name = folder
        .file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .into_owned();
    for e in std::fs::read_dir(folder).into_iter().flatten().flatten() {
        let path = e.path();
        if jsonl(&path) {
            if let Some(s) = path.file_stem().and_then(|s| s.to_str()) {
                out.push(Transcript {
                    session: s.into(),
                    folder: name.clone(),
                    path,
                    rollout: false,
                });
            }
        } else if let Some(session) = e.file_name().to_str() {
            let mut dirs = vec![path.join("subagents")];
            while let Some(d) = dirs.pop() {
                for e in std::fs::read_dir(&d).into_iter().flatten().flatten() {
                    let p = e.path();
                    if e.file_type().is_ok_and(|t| t.is_dir()) {
                        dirs.push(p);
                    } else if jsonl(&p) {
                        out.push(Transcript {
                            session: session.into(),
                            folder: name.clone(),
                            path: p,
                            rollout: false,
                        });
                    }
                }
            }
        }
    }
}

pub struct Ledger {
    db: Connection,
    /// The folders Codex writes its rollout files under.
    pub rollouts: Vec<PathBuf>,
    /// Which sizes of request each model is priced apart above.
    table: Table,
}

impl Ledger {
    pub fn open(data_dir: &Path) -> Result<Self> {
        Self::open_waiting(data_dir, BUSY)
    }

    fn open_waiting(data_dir: &Path, busy: Duration) -> Result<Self> {
        let db = Connection::open(data_dir.join("tokens.db"))?;
        db.busy_timeout(busy)?;
        db.execute_batch(SCHEMA)?;
        billing::migrate(&db)?;
        Ok(Self {
            db,
            table: Table::load(None)?,
            rollouts: Vec::new(),
        })
    }

    fn meta(&self, key: &str) -> Result<Option<String>> {
        let q = "SELECT value FROM meta WHERE key = ?1";
        Ok(self.db.query_row(q, [key], |r| r.get(0)).optional()?)
    }

    fn set_meta(&self, key: &str, value: &str) -> Result<()> {
        let q = "INSERT OR REPLACE INTO meta VALUES (?1, ?2)";
        self.db.execute(q, [key, value])?;
        Ok(())
    }

    /// Takes from the log which session and which tasks each agent of `host` had. Only what
    /// is new since the last look.
    pub fn follow(&mut self, log: &Store, host: &str) -> Result<()> {
        /// The events `follow_one` reads.
        const TYPES: [&str; 9] = [
            "agent.usage",
            "agent.up",
            "agent.renamed",
            "spawn.requested",
            "spawn.result",
            "task.assigned",
            "task.unassigned",
            "task.state",
            "task.renamed",
        ];
        // A replaced replica knows nothing of the cursor: its log is taken from the start,
        // which adds nothing twice.
        let mut seq = match self.meta("cursor")? {
            // The row of an event the hub refused and took later stands at the end now, not
            // where this read ended (#2974).
            Some(id) => {
                let read = self.meta("cursor_seq")?.and_then(|s| s.parse().ok());
                let at = log.seq_of(&id)?.unwrap_or(0);
                read.map_or(at, |read: i64| at.min(read))
            }
            None => 0,
        };
        let own = format!("agent:{host}/");
        loop {
            let page = log.of_types(&TYPES, seq, "", 5000)?;
            let Some((last_seq, last)) = page.last() else {
                return Ok(());
            };
            seq = *last_seq;
            let tx = self.db.unchecked_transaction()?;
            for (_, e) in &page {
                self.follow_one(e, &own)?;
            }
            self.set_meta("cursor", &last.id)?;
            self.set_meta("cursor_seq", &last_seq.to_string())?;
            tx.commit()?;
        }
    }

    /// Whether the rename `event` is not applied yet. A log taken from the start again holds
    /// renames already applied, and a name one of them freed may be a new agent's by now.
    fn first_time(&self, event: &str) -> Result<bool> {
        let q = "INSERT OR IGNORE INTO renames VALUES (?1)";
        Ok(self.db.execute(q, [event])? == 1)
    }

    fn follow_one(&self, e: &Event, own: &str) -> Result<()> {
        let Body::Known(k) = &e.body else {
            return Ok(());
        };
        let ms = e.ts.timestamp_millis();
        let end = |task: &str| {
            self.db.execute(
                "UPDATE holds SET until = ?2 WHERE task = ?1 AND until IS NULL AND since <= ?2",
                params![task, ms],
            )
        };
        let rename = |column: &str, from: &str, to: &str| -> Result<()> {
            for table in [
                "answers", "holds", "sessions", "trees", "kinds", "dirty", "sent",
            ] {
                let has = match column {
                    "task" => matches!(table, "answers" | "holds" | "dirty" | "sent"),
                    _ => true,
                };
                if has {
                    let q =
                        format!("UPDATE OR REPLACE {table} SET {column} = ?2 WHERE {column} = ?1");
                    self.db.execute(&q, [from, to])?;
                }
            }
            Ok(())
        };
        match k {
            Known::AgentUsage(u) if u.agent.starts_with(own) => {
                if let Some(s) = &u.context_session {
                    self.db.execute(
                        "INSERT OR IGNORE INTO sessions VALUES (?1, ?2, ?3)",
                        params![s, u.agent, e.project],
                    )?;
                }
            }
            // An agent spawned in place shares its directory with others: no folder of its own.
            Known::SpawnRequested(s) if s.agent.starts_with(own) && !s.in_place => {
                self.db.execute(
                    "INSERT OR IGNORE INTO trees VALUES (?1, ?2, ?3, NULL, ?4)",
                    params![e.id, s.agent, e.project, ms],
                )?;
            }
            Known::SpawnResult(r) => {
                if let (Some(request), Some(tree)) = (&e.re, &r.worktree) {
                    self.db.execute(
                        "UPDATE trees SET folder = ?2 WHERE event = ?1",
                        [request, &crate::transcripts::encode(tree)],
                    )?;
                }
            }
            Known::AgentUp(u) if u.agent.starts_with(own) => {
                if let Some(kind) = &u.kind {
                    self.db.execute(
                        "INSERT OR REPLACE INTO kinds VALUES (?1, ?2)",
                        [&u.agent, kind],
                    )?;
                }
            }
            Known::TaskAssigned(a) => {
                if let Some(task) = &e.task {
                    end(task)?;
                    if a.agent.starts_with(own) {
                        self.db.execute(
                            "INSERT OR IGNORE INTO holds VALUES (?1, ?2, ?3, ?4, ?5, NULL)",
                            params![e.id, a.agent, task, e.project, ms],
                        )?;
                    }
                }
            }
            Known::TaskUnassigned(_) => {
                if let Some(task) = &e.task {
                    end(task)?;
                }
            }
            Known::TaskState(s)
                if matches!(
                    s.state,
                    TaskState::Completed | TaskState::Failed | TaskState::Canceled
                ) =>
            {
                if let Some(task) = &e.task {
                    end(task)?;
                }
            }
            Known::AgentRenamed(r) => {
                if let Some(from) = &r.from
                    && self.first_time(&e.id)?
                {
                    rename("agent", from, &r.agent)?;
                }
            }
            Known::TaskRenamed(r) => {
                if let (Some(from), Some(to)) = (&e.task, &r.to)
                    && self.first_time(&e.id)?
                {
                    rename("task", from, to)?;
                }
            }
            _ => {}
        }
        Ok(())
    }

    /// Reads what is new in the transcripts under the `projects` dirs, up to `budget` bytes,
    /// oldest file first. True once every file is read to its end.
    pub fn read(&mut self, projects: &[PathBuf], now: DateTime<Utc>, budget: u64) -> Result<bool> {
        let mut found = Vec::new();
        for folder in projects
            .iter()
            .flat_map(|d| std::fs::read_dir(d).into_iter().flatten().flatten())
        {
            in_folder(&folder.path(), &mut found);
        }
        for d in &self.rollouts {
            codex::rollouts_under(d, &mut found);
        }
        let oldest = std::time::SystemTime::from(now - chrono::Duration::days(KEEP_DAYS));
        let mut found: Vec<_> = found
            .into_iter()
            .filter_map(|t| {
                let m = std::fs::metadata(&t.path).ok()?;
                let changed = m.modified().ok()?;
                (changed >= oldest).then_some((changed, m.len(), t))
            })
            .collect();
        found.sort_by(|a, b| (a.0, &a.2.path).cmp(&(b.0, &b.2.path)));
        let mut left = budget;
        for (_, len, t) in found {
            let from = self.offset(&t.path)?;
            if from == len {
                continue;
            }
            if left == 0 {
                return Ok(false);
            }
            match self.read_file(&t, now, left, None) {
                Ok((read, whole)) => {
                    left = left.saturating_sub(read);
                    if !whole {
                        return Ok(false);
                    }
                }
                // Gone since the listing: the count before its delete took it.
                Err(Unread::File(e)) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(Unread::File(e)) => {
                    eprintln!("agent-fleet host: tokens: a transcript was not read: {e}");
                    self.unread(&[&t], now)?;
                }
                Err(Unread::Ledger(e)) => return Err(e),
            }
        }
        Ok(true)
    }

    fn offset(&self, path: &Path) -> Result<u64> {
        let q = "SELECT offset FROM files WHERE path = ?1";
        let at: Option<i64> = self
            .db
            .query_row(q, [path.to_string_lossy()], |r| r.get(0))
            .optional()?;
        Ok(at.unwrap_or(0) as u64)
    }

    /// Takes the whole lines after the file's saved offset: how many bytes, and whether that
    /// was all of them. A line still being written is left for the next look.
    fn read_file(
        &mut self,
        t: &Transcript,
        now: DateTime<Utc>,
        budget: u64,
        deadline: Option<Instant>,
    ) -> Result<(u64, bool), Unread> {
        let mut at = self.offset(&t.path).map_err(Unread::Ledger)?;
        let mut file = std::fs::File::open(&t.path).map_err(Unread::File)?;
        // Shorter than what was read: rewritten. The answer ids keep it from counting twice.
        if file.metadata().map_err(Unread::File)?.len() < at {
            at = 0;
        }
        file.seek(SeekFrom::Start(at)).map_err(Unread::File)?;
        let mut lines = BufReader::new(file);
        let oldest = now - chrono::Duration::days(KEEP_DAYS);
        // Inside a transaction of the caller's (`before_delete`) the caller commits.
        let tx = match self.db.is_autocommit() {
            true => Some(self.db.unchecked_transaction()?),
            false => None,
        };
        self.folder_of(&t.session, &t.folder)?;
        let mut rollout = match t.rollout {
            true => Some(self.rollout_state(&t.path, at).map_err(Unread::Ledger)?),
            false => None,
        };
        let (mut read, mut line, mut whole) = (0u64, Vec::new(), true);
        loop {
            line.clear();
            let n = lines.read_until(b'\n', &mut line).map_err(Unread::File)?;
            if n == 0 || line.last() != Some(&b'\n') {
                break;
            }
            read += n as u64;
            match &mut rollout {
                Some(r) => self.rollout_line(r, &line, &t.session, oldest),
                None => self.answer(&line, &t.session, oldest),
            }
            .map_err(Unread::Ledger)?;
            if read >= budget || deadline.is_some_and(|d| Instant::now() >= d) {
                whole = lines.fill_buf().map_err(Unread::File)?.is_empty();
                break;
            }
        }
        if let Some(r) = &rollout {
            self.save_rollout(&t.path, r, at + read)
                .map_err(Unread::Ledger)?;
        }
        self.db.execute(
            "INSERT OR REPLACE INTO files VALUES (?1, ?2)",
            params![t.path.to_string_lossy(), (at + read) as i64],
        )?;
        if let Some(tx) = tx {
            tx.commit()?;
        }
        Ok((read, whole))
    }

    /// One transcript line: an answer's counts, when it is one.
    fn answer(&self, line: &[u8], session: &str, oldest: DateTime<Utc>) -> Result<()> {
        if !line.windows(7).any(|w| w == b"\"usage\"") {
            return Ok(());
        }
        let Ok(v) = serde_json::from_slice::<Value>(line) else {
            return Ok(());
        };
        let message = &v["message"];
        let usage = &message["usage"];
        let (Some(id), Some(at)) = (
            message["id"].as_str().or(v["requestId"].as_str()),
            v["timestamp"]
                .as_str()
                .and_then(|t| DateTime::parse_from_rfc3339(t).ok()),
        ) else {
            return Ok(());
        };
        // `<synthetic>` is the program's own note, not an answer of a model.
        let Some(model) = label(&message["model"]) else {
            return Ok(());
        };
        if v["type"] != "assistant" || !usage.is_object() || at < oldest {
            return Ok(());
        }
        let n = |k: &str| usage[k].as_u64().map(|n| n as i64);
        // The lines of one answer may differ: the one with the most output is the whole one.
        // A copy in another session's file changes nothing.
        let prompt = [
            "input_tokens",
            "cache_creation_input_tokens",
            "cache_read_input_tokens",
        ];
        let prompt: i64 = prompt.iter().filter_map(|k| n(k)).sum();
        self.db.execute(
            "INSERT INTO answers (id, session, at, model, effort, input, cache_write, cache_read, output,
               long, off, prompt, billed)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, 1)
             ON CONFLICT (id) DO UPDATE SET input = excluded.input, cache_write = excluded.cache_write,
               cache_read = excluded.cache_read, output = excluded.output,
               long = excluded.long, off = excluded.off, prompt = excluded.prompt, billed = 1
             WHERE excluded.session = answers.session AND excluded.output > answers.output",
            params![
                id,
                session,
                at.timestamp_millis(),
                model,
                label(&v["effort"]),
                n("input_tokens"),
                n("cache_creation_input_tokens"),
                n("cache_read_input_tokens"),
                n("output_tokens"),
                usage["cache_creation"]["ephemeral_1h_input_tokens"]
                    .as_u64()
                    .map(|n| n as i64),
                billing::claude_off_list(usage),
                prompt,
            ],
        )?;
        Ok(())
    }

    /// The folder a session's file lies in, or the one it says it ran in; the first one stands.
    fn folder_of(&self, session: &str, folder: &str) -> rusqlite::Result<()> {
        if !folder.is_empty() {
            let q = "INSERT OR IGNORE INTO folders VALUES (?1, ?2)";
            self.db.execute(q, [session, folder])?;
        }
        Ok(())
    }

    /// Something of these transcripts' sessions could not be read today: their totals are
    /// partial. One mark a session, all in one write.
    fn unread(&self, files: &[&Transcript], now: DateTime<Utc>) -> Result<()> {
        let tx = self.db.unchecked_transaction()?;
        for t in files {
            self.folder_of(&t.session, &t.folder)?;
            self.db.execute(
                "INSERT OR IGNORE INTO answers (id, session, at, gap) VALUES (?1, ?2, ?3, 'unread')",
                params![
                    format!("unread:{}:{}", t.session, now.date_naive()),
                    t.session,
                    now.timestamp_millis()
                ],
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    /// Counts the transcripts of a projects folder that is about to be removed, until
    /// `deadline` for the whole of it. What was not counted by then is marked unread; nothing
    /// here stops the removal.
    ///
    /// It commits each `batch`, not each transcript: a commit waits for the disk several times,
    /// which on a slow one spends the limit (#1760). Between two the ledger is free for others.
    fn before_delete(
        &mut self,
        files: &[Transcript],
        now: DateTime<Utc>,
        deadline: Instant,
        batch: Duration,
    ) {
        let mut missed = Vec::new();
        // What the open transaction read, and since when it is open.
        let (mut pending, mut since) = (Vec::new(), None::<Instant>);
        for t in files {
            loop {
                if Instant::now() >= deadline {
                    missed.push(t);
                    break;
                }
                // Each batch reads something before it may end.
                let full = since.is_some_and(|s| s.elapsed() >= batch) && !pending.is_empty();
                // Autocommit here: sqlite rolled the transaction back itself (a full disk).
                if full || (since.is_some() && self.db.is_autocommit()) {
                    if !self.commit_by(deadline) {
                        missed.append(&mut pending);
                    }
                    pending.clear();
                    since = None;
                    // Longer than sqlite sleeps between two tries of a waiting writer.
                    std::thread::sleep(BETWEEN_BATCHES);
                }
                let Some(from) = since else {
                    match self.db.execute_batch("BEGIN IMMEDIATE") {
                        Ok(()) => since = Some(Instant::now()),
                        Err(_) => std::thread::sleep(Duration::from_millis(50)),
                    }
                    continue;
                };
                let until = deadline.min(from + batch);
                let read = self.read_file(t, now, u64::MAX, Some(until));
                pending.push(t);
                match read {
                    Ok((_, true)) => {}
                    // The batch is full, not the time: the same file goes on in the next one.
                    Ok((_, false)) if Instant::now() < deadline => continue,
                    Ok((_, false)) => missed.push(t),
                    Err(Unread::File(e)) if e.kind() == std::io::ErrorKind::NotFound => {}
                    Err(Unread::File(_)) => missed.push(t),
                    // Busy: the file is still there to read a moment later.
                    Err(Unread::Ledger(_)) => {
                        std::thread::sleep(Duration::from_millis(50));
                        continue;
                    }
                }
                break;
            }
        }
        // What was read is written also when the time is up.
        if since.is_some() && !self.commit_by(deadline.max(Instant::now() + BUSY_BEFORE_DELETE)) {
            missed.append(&mut pending);
        }
        if !missed.is_empty()
            && let Err(e) = self.unread(&missed, now)
        {
            eprintln!("agent-fleet: tokens: a delete's uncounted transcripts: {e:#}");
        }
    }

    /// Commits the open transaction, waiting for a reader until `deadline`. False: its writes
    /// are lost, also when sqlite rolled it back itself.
    fn commit_by(&self, deadline: Instant) -> bool {
        while !self.db.is_autocommit() {
            match self.db.execute_batch("COMMIT") {
                Ok(()) => return true,
                Err(_) if Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(50));
                }
                Err(e) => {
                    eprintln!("agent-fleet: tokens: a delete's counts not written: {e:#}");
                    let _ = self.db.execute_batch("ROLLBACK");
                    return false;
                }
            }
        }
        false
    }

    /// Gives each answer whose agent is known to that agent and a task: the latest assigned of the
    /// tasks it held then, else the last it had held, else none.
    fn attribute(&mut self, now: DateTime<Utc>) -> Result<()> {
        let tx = self.db.unchecked_transaction()?;
        // By the session, else by the folder: of the newest spawn there before the answer.
        let free: Vec<(i64, i64, String, String)> = {
            let mut q = self.db.prepare(
                "SELECT rowid, at, agent, project FROM (
                   SELECT a.rowid, a.at,
                     COALESCE(s.agent, t.agent) AS agent, COALESCE(s.project, t.project) AS project
                   FROM answers a
                   LEFT JOIN sessions s ON s.session = a.session
                   LEFT JOIN folders f ON f.session = a.session AND s.session IS NULL
                   LEFT JOIN trees t ON t.event = (SELECT event FROM trees
                     WHERE folder = f.folder AND since <= a.at ORDER BY since DESC LIMIT 1)
                   WHERE a.agent IS NULL AND a.at <= ?1)
                 WHERE agent IS NOT NULL",
            )?;
            let row = |r: &rusqlite::Row| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?));
            q.query_map([(now - SETTLE).timestamp_millis()], row)?
                .collect::<rusqlite::Result<_>>()?
        };
        let mut held = self.db.prepare(
            "SELECT task, project FROM holds WHERE agent = ?1 AND since <= ?2
             ORDER BY (until IS NULL OR until > ?2) DESC,
                      CASE WHEN until IS NULL OR until > ?2 THEN since ELSE until END DESC
             LIMIT 1",
        )?;
        for (row, at, agent, project) in free {
            let task: Option<(String, String)> = held
                .query_row(params![agent, at], |r| Ok((r.get(0)?, r.get(1)?)))
                .optional()?;
            let (task, project) = task.unwrap_or((String::new(), project));
            self.db.execute(
                "UPDATE answers SET agent = ?2, task = ?3, project = ?4 WHERE rowid = ?1",
                params![row, agent, task, project],
            )?;
        }
        drop(held);
        // Work the ledger may not have counted makes its task's total partial: `program`, of a
        // program that tells no counts; `unfound`, of one whose file is found by folder and was
        // not. A transcript is found by the session the agent reported, so those are left out.
        self.db.execute(
            "INSERT OR IGNORE INTO answers (id, at, gap, agent, task, project)
             SELECT 'program:' || h.event, h.since,
               IIF(k.kind IN (SELECT value FROM json_each(?3)), 'unfound', 'program'),
               h.agent, h.task, h.project
             FROM holds h JOIN kinds k ON k.agent = h.agent
             WHERE k.kind NOT IN (SELECT value FROM json_each(?2)) AND h.since >= ?1
               AND NOT (k.kind IN (SELECT value FROM json_each(?3)) AND EXISTS (
                 SELECT 1 FROM answers a WHERE a.agent = h.agent AND a.id GLOB 'codex:*'))",
            params![
                (now - chrono::Duration::days(KEEP_DAYS)).timestamp_millis(),
                serde_json::to_string(&kinds_of(|l| matches!(l, TokenLog::Transcripts)))?,
                serde_json::to_string(&kinds_of(|l| matches!(l, TokenLog::Rollouts(_))))?
            ],
        )?;
        // Its file was found after all: the total is sent again without the gap. Only a rollout's
        // answer says so, as one name may have been two programs.
        self.db.execute(
            "UPDATE answers SET gap = 'found' WHERE gap = 'unfound' AND EXISTS (
               SELECT 1 FROM answers a WHERE a.agent = answers.agent AND a.id GLOB 'codex:*')",
            [],
        )?;
        tx.commit()?;
        Ok(())
    }

    /// The totals to send now, at most `limit`: those that changed, of an agent that is down
    /// or on another task by now, or not sent within the hour.
    pub fn due(
        &mut self,
        state: &State,
        host: &str,
        now: DateTime<Utc>,
        limit: usize,
    ) -> Result<Vec<Report>> {
        self.attribute(now)?;
        let oldest = (now - chrono::Duration::days(KEEP_DAYS - 1))
            .date_naive()
            .to_string();
        let keys: Vec<(String, String, String)> = {
            let mut q = self
                .db
                .prepare("SELECT agent, task, day FROM dirty WHERE day >= ?1 ORDER BY day")?;
            let row = |r: &rusqlite::Row| Ok((r.get(0)?, r.get(1)?, r.get(2)?));
            q.query_map([&oldest], row)?
                .collect::<rusqlite::Result<_>>()?
        };
        let mut out = Vec::new();
        for (agent, task, day) in keys {
            if out.len() >= limit {
                break;
            }
            let Ok(date) = day.parse() else { continue };
            let Some((report, body)) = self.total(host, &agent, &task, date)? else {
                continue;
            };
            let sent: Option<(i64, String)> = self
                .db
                .query_row(
                    "SELECT at, body FROM sent WHERE agent = ?1 AND task = ?2 AND day = ?3",
                    [&agent, &task, &day],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()?;
            match sent {
                Some((_, was)) if was == body => self.clean(&agent, &task, &day)?,
                Some((at, _))
                    if now.timestamp_millis() - at < EVERY.num_milliseconds()
                        && state.agents.contains_key(&agent)
                        && !self.moved_on(&agent, &task)? => {}
                _ => out.push(report),
            }
        }
        Ok(out)
    }

    /// Whether `agent` holds a task that is not `task`, and no longer holds `task`.
    fn moved_on(&self, agent: &str, task: &str) -> Result<bool> {
        let q = "SELECT EXISTS (SELECT 1 FROM holds WHERE agent = ?1 AND until IS NULL AND task <> ?2)
                 AND NOT EXISTS (SELECT 1 FROM holds WHERE agent = ?1 AND until IS NULL AND task = ?2)";
        Ok(self.db.query_row(q, [agent, task], |r| r.get(0))?)
    }

    /// The total so far of one agent, task and day, and the text it is compared by.
    fn total(
        &self,
        host: &str,
        agent: &str,
        task: &str,
        day: chrono::NaiveDate,
    ) -> Result<Option<(Report, String)>> {
        let from = day.and_time(chrono::NaiveTime::MIN).and_utc();
        let to = from + chrono::Duration::days(1);
        let range = params![agent, task, from.timestamp_millis(), to.timestamp_millis()];
        const KEY: &str = "agent = ?1 AND task = ?2 AND at >= ?3 AND at < ?4";
        let mut models = Vec::new();
        let mut q = self.db.prepare_cached(&format!(
            "SELECT model, effort, SUM(input), SUM(cache_write), SUM(cache_read), SUM(output),
                    MIN(billed IS NOT NULL OR COALESCE(input, 0) + COALESCE(cache_write, 0)
                        + COALESCE(cache_read, 0) + COALESCE(output, 0) = 0)
             FROM answers WHERE {KEY} AND gap IS NULL GROUP BY model, effort ORDER BY model, effort"
        ))?;
        let mut rows = q.query(range)?;
        while let Some(r) = rows.next()? {
            let n = |i| -> rusqlite::Result<Option<u64>> {
                Ok(r.get::<_, Option<i64>>(i)?.map(|n| n as u64))
            };
            let (model, effort): (String, Option<String>) = (r.get(0)?, r.get(1)?);
            // One answer read without it, and the price of the whole sum is unknown.
            let billing = if r.get(6)? {
                let range = (agent, task, from.timestamp_millis(), to.timestamp_millis());
                Some(self.billing(KEY, range, &model, effort.as_deref())?)
            } else {
                None
            };
            models.push(ModelTokens {
                billing,
                model,
                effort,
                input: n(2)?,
                cache_write: n(3)?,
                cache_read: n(4)?,
                output: n(5)?,
            });
        }
        // A session with an unread part makes every total it is in partial.
        let mut q = self.db.prepare_cached(&format!(
            "SELECT gap FROM answers WHERE {KEY} AND gap IN ('program', 'unfound', 'unread')
             UNION SELECT u.gap FROM answers u WHERE u.gap = 'unread' AND u.session IN
                 (SELECT session FROM answers WHERE {KEY})"
        ))?;
        let gaps: BTreeSet<TokenGap> = q
            .query_map(range, |r| r.get::<_, String>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?
            .iter()
            .map(|g| match g.as_str() {
                "unread" => TokenGap::Unread,
                _ => TokenGap::Program,
            })
            .collect();
        // Nothing to count is still a report where a gap was taken back.
        let q = format!("SELECT project FROM answers WHERE {KEY} LIMIT 1");
        let project: Option<String> = self.db.query_row(&q, range, |r| r.get(0)).optional()?;
        let Some(project) = project else {
            return Ok(None);
        };
        let used = TokensUsed {
            host: host.into(),
            agent: agent.into(),
            day,
            models,
            gaps: gaps.into_iter().collect(),
        };
        let body = serde_json::to_string(&(&used.models, &used.gaps))?;
        let task = (!task.is_empty()).then(|| task.to_string());
        Ok(Some((
            Report {
                project,
                task,
                used,
            },
            body,
        )))
    }

    fn clean(&self, agent: &str, task: &str, day: &str) -> Result<()> {
        let q = "DELETE FROM dirty WHERE agent = ?1 AND task = ?2 AND day = ?3";
        self.db.execute(q, [agent, task, day])?;
        Ok(())
    }

    /// `report` was written: it is not sent again until it changes.
    pub fn sent(&mut self, report: &Report, now: DateTime<Utc>) -> Result<()> {
        let u = &report.used;
        let task = report.task.clone().unwrap_or_default();
        let day = u.day.to_string();
        let body = serde_json::to_string(&(&u.models, &u.gaps))?;
        self.db.execute(
            "INSERT OR REPLACE INTO sent VALUES (?1, ?2, ?3, ?4, ?5)",
            params![u.agent, task, day, now.timestamp_millis(), body],
        )?;
        self.clean(&u.agent, &task, &day)
    }

    /// Once a day: drops what is older than the days kept, and the offsets of files that are
    /// gone.
    pub fn prune(&mut self, now: DateTime<Utc>) -> Result<()> {
        let today = now.date_naive().to_string();
        if self.meta("pruned")?.as_deref() == Some(&today) {
            return Ok(());
        }
        // A day more than is read, so a copy of an old answer still finds its first.
        let old = now - chrono::Duration::days(KEEP_DAYS + 1);
        let tx = self.db.unchecked_transaction()?;
        self.db.execute(
            "DELETE FROM answers WHERE at < ?1",
            [old.timestamp_millis()],
        )?;
        for table in ["dirty", "sent"] {
            let q = format!("DELETE FROM {table} WHERE day < ?1");
            self.db.execute(&q, [old.date_naive().to_string()])?;
        }
        let paths: BTreeMap<String, ()> = self
            .db
            .prepare("SELECT path FROM files")?
            .query_map([], |r| Ok((r.get(0)?, ())))?
            .collect::<rusqlite::Result<_>>()?;
        for path in paths.keys().filter(|p| !Path::new(p).exists()) {
            self.db
                .execute("DELETE FROM files WHERE path = ?1", [path])?;
        }
        self.set_meta("pruned", &today)?;
        tx.commit()?;
        Ok(())
    }
}

/// The kinds whose token log is one `of` takes.
fn kinds_of(of: fn(TokenLog) -> bool) -> Vec<&'static str> {
    let programs = crate::program::all().iter().filter(|p| of(p.token_log));
    programs.map(|p| p.kind).collect()
}

/// Where this host's programs leave their rollout files.
pub fn rollout_dirs() -> Vec<PathBuf> {
    let (Some(home), _) = crate::transcripts::live_dirs() else {
        return Vec::new();
    };
    let dir = |p: &&Program| match p.token_log {
        TokenLog::Rollouts(dir) => Some(dir(&home)),
        _ => None,
    };
    crate::program::all().iter().filter_map(dir).collect()
}

/// Counts a claude folder into the ledger of `data_dir` before it is removed: what a removal
/// calls. Takes `BEFORE_DELETE` at most, give or take one wait for a locked ledger.
pub fn count_before_delete(data_dir: &Path, folder: &Path) {
    count_within(data_dir, folder, Utc::now(), BEFORE_DELETE)
}

fn count_within(data_dir: &Path, folder: &Path, now: DateTime<Utc>, limit: Duration) {
    let deadline = Instant::now() + limit;
    let mut files = Vec::new();
    in_folder(folder, &mut files);
    let busy = BUSY_BEFORE_DELETE.min(limit.max(Duration::from_millis(10)));
    loop {
        match Ledger::open_waiting(data_dir, busy) {
            Ok(mut l) => return l.before_delete(&files, now, deadline, BATCH),
            Err(e) if Instant::now() >= deadline => {
                eprintln!("agent-fleet: tokens: not counted before the delete: {e:#}");
                return;
            }
            Err(_) => std::thread::sleep(Duration::from_millis(50)),
        }
    }
}

mod billing;
mod codex;
pub mod report;
#[cfg(test)]
mod tests;
