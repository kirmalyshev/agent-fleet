//! What Devin leaves on a host (#1452): a session per agent in the CLI's one database, and
//! every installed version beside the current one. A retire deletes the agent's sessions with
//! `devin rm --force`; the sweep retries one that failed (#2439) and removes the versions
//! nothing uses. It also compacts the database while no Devin runs: the only write to it here.

use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use chrono::{DateTime, Utc};

use crate::program::account::{Sessions, sessions_of as sessions_kept};
pub(crate) use crate::program::devin::cli_dir;
use crate::sweep::Keep;

/// How long one `devin rm` may run.
const RM_LIMIT: Duration = Duration::from_secs(30);

/// The dir under `cli_dir` of the sessions still to delete, one file named by each id that
/// holds what the database said of it then (`mark`). A retire notes them before it asks Devin,
/// so a failure or a restart loses none.
const QUEUE: &str = "agent-fleet-rm";

/// The database is compacted once deleted rows leave this much of it free.
const VACUUM_MIN: u64 = 256 * 1024 * 1024;

/// The most the database may hold in use and still be compacted: the copy is what a Devin
/// started meanwhile waits for, and its last part, the checkpoint, cannot be interrupted.
const VACUUM_MAX_COPY: u64 = 512 * 1024 * 1024;

/// How long the compaction may write before it is interrupted: a Devin started meanwhile
/// cannot write to the database until then.
const VACUUM_LIMIT: Duration = Duration::from_secs(60);

/// How long the compaction waits for a lock before it gives up.
const VACUUM_BUSY: Duration = Duration::from_secs(1);

/// A version younger than this may be an update that `current` does not point to yet.
const SETTLED: Duration = Duration::from_secs(3600);

/// The Devin sessions a retire of `wt` deletes: those the agent of `spawn` ran there since it
/// was asked for, when its profile is `devin`'s and the tree was its own. None for an in-place
/// spawn, whose directory is shared, an adopted agent, whose tree the fleet did not make, or
/// with no spawn: a session there may be a person's.
pub fn sessions_of(
    cfg: &crate::fleet_config::FleetConfig,
    spawn: Option<&crate::state::Spawn>,
    wt: &str,
) -> Vec<String> {
    let Some(sp) = spawn.filter(|s| !s.request.in_place && !s.adopted) else {
        return Vec::new();
    };
    let devin = cfg
        .profiles
        .get(&sp.request.profile)
        .is_some_and(|p| sessions_kept(&p.kind) == Sessions::Devin);
    let (true, Some(cli)) = (devin, cli_dir()) else {
        return Vec::new();
    };
    sessions_in(&cli.join("sessions.db"), wt, sp.since).unwrap_or_else(|e| {
        eprintln!("agent-fleet: devin's sessions of {wt} unread, none deleted: {e:#}");
        Vec::new()
    })
}

fn sessions_in(db: &Path, wt: &str, since: DateTime<Utc>) -> anyhow::Result<Vec<String>> {
    let conn =
        rusqlite::Connection::open_with_flags(db, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    let mut q = conn.prepare(
        "select id from sessions where working_directory in (?1, ?2) and created_at >= ?3",
    )?;
    let ids = q.query_map(
        rusqlite::params![wt, crate::scan::real(wt), since.timestamp()],
        |r| r.get(0),
    )?;
    Ok(ids.collect::<Result<_, _>>()?)
}

/// Note each session in the queue, then delete them on a blocking thread nobody waits for:
/// the retire is done whatever Devin says. What stays queued, the sweep decides and reports.
pub fn remove_sessions(ids: &[String]) {
    let Some(cli) = cli_dir().filter(|_| !ids.is_empty()) else {
        return;
    };
    let ids: Vec<String> = ids.iter().filter(|id| plain(id)).cloned().collect();
    let queue = cli.join(QUEUE);
    for id in &ids {
        let now = mark(&cli.join("sessions.db"), id).ok().flatten();
        let noted = std::fs::create_dir_all(&queue)
            .and_then(|()| std::fs::write(queue.join(id), now.unwrap_or_default()));
        if let Err(e) = noted {
            eprintln!("agent-fleet: devin session {id} not noted, not deleted: {e}");
        }
    }
    tokio::task::spawn_blocking(move || {
        let procs = crate::scan::Procs::read();
        for id in ids {
            match delete(&cli, &id, &procs, RM_LIMIT) {
                Delete::Done => eprintln!("agent-fleet: devin session {id} deleted"),
                Delete::Taken(why) => eprintln!("agent-fleet: devin session {id} kept: {why}"),
                Delete::Failed(why) => eprintln!("agent-fleet: devin rm {id}: {why}"),
                // The rest stays noted: a Devin that hangs would hang on each.
                Delete::Hung(why) => {
                    eprintln!("agent-fleet: devin rm {id}: {why}");
                    break;
                }
            }
        }
    });
}

/// An id that is a file name in the queue and an argument to Devin, never a path or a flag.
fn plain(id: &str) -> bool {
    !id.is_empty() && !id.starts_with(['-', '.']) && !id.contains('/')
}

/// What the database says of session `id` that changes when somebody takes it up: when it was
/// last used and where. `None` when there is no database or it holds no such session.
fn mark(db: &Path, id: &str) -> rusqlite::Result<Option<String>> {
    use rusqlite::OptionalExtension;
    if matches!(db.try_exists(), Ok(false)) {
        return Ok(None);
    }
    let conn =
        rusqlite::Connection::open_with_flags(db, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    conn.query_row(
        "select last_activity_at, working_directory from sessions where id = ?1",
        [id],
        |r| {
            Ok(format!(
                "{}\n{}",
                r.get::<_, i64>(0)?,
                r.get::<_, String>(1)?
            ))
        },
    )
    .optional()
}

/// Why a running Devin may be on session `id`: one names it, or resumes one it does not name.
fn taken_up(procs: &crate::scan::Procs, id: &str) -> Option<&'static str> {
    if procs.0.is_empty() {
        return Some("the processes are unread");
    }
    procs
        .0
        .values()
        .filter(|p| is_devin(&p.name))
        .find_map(|p| {
            let args: Vec<&str> = p.args.as_deref()?.split_whitespace().collect();
            if args.iter().any(|a| a.split('=').any(|a| a == id)) {
                return Some("a devin runs on it");
            }
            let unnamed = args.iter().enumerate().any(|(i, a)| {
                matches!(*a, "-r" | "--resume")
                    && args.get(i + 1).is_none_or(|n| n.starts_with('-'))
            });
            unnamed.then_some("a devin resumes a session it does not name")
        })
}

/// Whether a process of this name is a program that keeps its sessions as Devin does.
fn is_devin(name: &str) -> bool {
    crate::program::Program::of_process(name)
        .is_some_and(|p| sessions_kept(p.kind) == Sessions::Devin)
}

/// How one try at a queued session ended.
enum Delete {
    /// Devin deleted it, or the database no longer holds it: it left the queue.
    Done,
    /// It may be somebody's now: not deleted.
    Taken(String),
    /// Devin refused: it stays queued.
    Failed(String),
    /// Devin ran past the limit: it stays queued, and no other is tried now.
    Hung(String),
}

/// Delete one queued session, if it is still what it was when noted and no Devin is on it.
fn delete(cli: &Path, id: &str, procs: &crate::scan::Procs, limit: Duration) -> Delete {
    if !plain(id) {
        return Delete::Taken("its id is not a session's".into());
    }
    let (db, note) = (cli.join("sessions.db"), cli.join(QUEUE).join(id));
    let left = || {
        let _ = std::fs::remove_file(&note);
        Delete::Done
    };
    let now = match mark(&db, id) {
        Ok(Some(now)) => now,
        Ok(None) => return left(),
        Err(e) => return Delete::Taken(format!("whether it changed cannot be told: {e}")),
    };
    match std::fs::read_to_string(&note) {
        Ok(then) if then == now => {}
        Ok(then) if !then.is_empty() => return Delete::Taken("used since it was noted".into()),
        _ => return Delete::Taken("what it was when noted is not known".into()),
    }
    if let Some(why) = taken_up(procs, id) {
        return Delete::Taken(why.into());
    }
    // The installed CLI first: a service's PATH may not have it.
    let installed = cli.join("_versions/current/bin/devin");
    let bin = Some(installed)
        .filter(|p| p.is_file())
        .unwrap_or_else(|| "devin".into());
    match rm(&bin, id, limit) {
        Ok(()) => left(),
        Err(_) if matches!(mark(&db, id), Ok(None)) => left(),
        Err(e) if e.is::<crate::kill::TimedOut>() => Delete::Hung(format!("{e:#}")),
        Err(e) => Delete::Failed(format!("{e:#}")),
    }
}

/// How one `devin rm --force` ended: without `--force` it asks for a confirmation. Its stdin is
/// `/dev/null`; past `limit` its process group is killed.
fn rm(bin: &Path, id: &str, limit: Duration) -> anyhow::Result<()> {
    let mut c = std::process::Command::new(bin);
    c.args(["rm", "--force", id]);
    let out = crate::kill::limited_sync(c, limit)?;
    anyhow::ensure!(
        out.status.success(),
        "{}: {}",
        out.status,
        String::from_utf8_lossy(&out.stderr).trim()
    );
    Ok(())
}

/// Try what is still queued, naming in the report each that failed or is kept, then compact
/// the database, unless the disk is short: the copy would make it shorter.
pub async fn sweep_sessions(cli: &Path, floor_short: bool, rep: &mut crate::sweep::Report) {
    let dir = cli.to_path_buf();
    let done = tokio::task::spawn_blocking(move || {
        let mut rep = crate::sweep::Report::default();
        sweep_queue(&dir, &crate::scan::Procs::read(), RM_LIMIT, &mut rep);
        if !floor_short {
            let vacuum = Vacuum {
                min: VACUUM_MIN,
                max_copy: VACUUM_MAX_COPY,
                limit: VACUUM_LIMIT,
                fs: crate::sweep::real_fs,
            };
            vacuum.run(
                &dir.join("sessions.db"),
                || devin_runs(&dir, &crate::scan::Procs::read()),
                &mut rep,
            );
        }
        rep
    })
    .await;
    match done {
        Ok(done) => rep.absorb(done),
        Err(e) => eprintln!("agent-fleet host: devin sessions not swept: {e}"),
    }
}

/// The oldest note first; past one `devin rm` that hangs, the rest waits for the next sweep.
fn sweep_queue(
    cli: &Path,
    procs: &crate::scan::Procs,
    limit: Duration,
    rep: &mut crate::sweep::Report,
) {
    let mut queued: Vec<(Option<SystemTime>, String)> = std::fs::read_dir(cli.join(QUEUE))
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| {
            let noted = e.metadata().and_then(|m| m.modified()).ok();
            (noted, e.file_name().to_string_lossy().into_owned())
        })
        .collect();
    queued.sort();
    for (_, id) in queued {
        let session = format!("devin session {id}");
        let failed = |why| Keep::problem(format!("devin rm failed: {why}"));
        match delete(cli, &id, procs, limit) {
            Delete::Done => rep.removed.push(session),
            // Named this once: off the queue, it is a person's.
            Delete::Taken(why) => {
                let _ = std::fs::remove_file(cli.join(QUEUE).join(&id));
                let why = format!("noted for deletion and kept: {why}");
                rep.keep(session, 0, Keep::problem(why));
            }
            Delete::Failed(why) => rep.keep(session, 0, failed(why)),
            Delete::Hung(why) => {
                rep.keep(session, 0, failed(why));
                // To the back of the queue, or it would stand before the others every time.
                let note = cli.join(QUEUE).join(&id);
                let _ = std::fs::read(&note).and_then(|then| std::fs::write(&note, then));
                break;
            }
        }
    }
}

/// Whether a Devin may have the database open. An unread process table proves nothing.
fn devin_runs(cli: &Path, procs: &crate::scan::Procs) -> bool {
    procs.0.is_empty()
        || procs.0.values().any(|p| is_devin(&p.name))
        || runs_from(procs, &cli.join("_versions"))
}

/// A table whose rows `VACUUM` may number anew (no `INTEGER PRIMARY KEY`, not `WITHOUT ROWID`)
/// while something may refer to them by number: a full-text or other virtual table, or a
/// statement of the schema that says `rowid`, `_rowid_` or `oid`, also inside another name. In
/// doubt it is one.
fn renumbered(conn: &rusqlite::Connection) -> rusqlite::Result<Option<String>> {
    use rusqlite::OptionalExtension as _;
    let statements: Vec<String> = conn
        .prepare("select sql from sqlite_schema where sql is not null")?
        .query_map([], |r| r.get(0))?
        .collect::<Result<_, _>>()?;
    let by_number = statements.iter().any(|sql| {
        let sql = sql.to_ascii_lowercase();
        let words: Vec<&str> = sql
            .split(|c: char| !c.is_ascii_alphanumeric())
            .filter(|w| !w.is_empty())
            .collect();
        // `WITHOUT ROWID` refers to no row.
        sql.starts_with("create virtual table")
            || words.iter().enumerate().any(|(i, word)| {
                *word == "oid" || (*word == "rowid" && (i == 0 || words[i - 1] != "without"))
            })
    });
    if !by_number {
        return Ok(None);
    }
    // A primary key is the rowid itself when no index was made for it.
    conn.query_row(
        "select t.name from pragma_table_list as t
         where t.schema = 'main' and t.type in ('table', 'shadow') and not t.wr
           and substr(t.name, 1, 7) != 'sqlite_'
           and not ((select count(*) from pragma_table_info(t.name) where pk) = 1
             and (select upper(type) from pragma_table_info(t.name) where pk) = 'INTEGER'
             and not exists (select 1 from pragma_index_list(t.name) where origin = 'pk'))
         limit 1",
        [],
        |r| r.get(0),
    )
    .optional()
}

/// The dir SQLite writes `VACUUM`'s temp copy in: its own search, in its order.
fn sqlite_temp() -> Option<PathBuf> {
    ["SQLITE_TMPDIR", "TMPDIR"]
        .iter()
        .filter_map(std::env::var_os)
        .map(PathBuf::from)
        .chain(["/var/tmp", "/usr/tmp", "/tmp"].map(PathBuf::from))
        .find(|d| {
            let Ok(c) = std::ffi::CString::new(d.as_os_str().as_encoded_bytes()) else {
                return false;
            };
            // SAFETY: access(2) reads the NUL-terminated path.
            d.is_dir() && unsafe { libc::access(c.as_ptr(), libc::W_OK | libc::X_OK) } == 0
        })
}

/// One compaction's bounds.
struct Vacuum {
    /// Free pages worth the write, in bytes.
    min: u64,
    /// The most pages in use, in bytes, that are copied.
    max_copy: u64,
    limit: Duration,
    fs: crate::sweep::FsReader,
}

impl Vacuum {
    /// `VACUUM` the database when enough of it is free pages, no Devin runs and the disks
    /// hold the copy. A refusal or an interrupt leaves the file as it was, and the next sweep
    /// tries again.
    fn run(&self, db: &Path, running: impl Fn() -> bool, rep: &mut crate::sweep::Report) {
        if !db.is_file() {
            return;
        }
        if let Err(e) = self.vacuum(db, running, rep) {
            let why = Keep::problem(format!("not compacted: {e:#}"));
            rep.keep(db.display().to_string(), 0, why);
        }
    }

    fn vacuum(
        &self,
        db: &Path,
        running: impl Fn() -> bool,
        rep: &mut crate::sweep::Report,
    ) -> anyhow::Result<()> {
        let size = || {
            [db.to_path_buf(), db.with_extension("db-wal")]
                .iter()
                .filter_map(|p| std::fs::metadata(p).ok())
                .map(|m| m.len())
                .sum::<u64>()
        };
        // No `CREATE`: a database that went since the check is not made anew.
        let conn =
            rusqlite::Connection::open_with_flags(db, rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE)?;
        conn.busy_timeout(VACUUM_BUSY)?;
        let pragma = |name| conn.pragma_query_value(None, name, |r| r.get::<_, i64>(0));
        let page = pragma("page_size")? as u64;
        let free = pragma("freelist_count")? as u64 * page;
        if free < self.min || running() {
            return Ok(());
        }
        // A table this SQLite cannot read is one it must not rewrite.
        let tables: Vec<String> = conn
            .prepare("select name from sqlite_schema where type = 'table'")?
            .query_map([], |r| r.get(0))?
            .collect::<Result<_, _>>()?;
        for t in tables {
            conn.prepare(&format!("select * from \"{}\"", t.replace('"', "\"\"")))?;
        }
        if let Some(table) = renumbered(&conn)? {
            let why = format!(
                "not compacted: `VACUUM` may number the rows of `{table}` anew, and something \
                 may refer to them by number"
            );
            rep.keep(db.display().to_string(), free, Keep::plain(why));
            return Ok(());
        }
        // The copy holds the pages in use: in a temp file, then in the log beside the database.
        let copy = (pragma("page_count")? as u64 * page).saturating_sub(free);
        if copy > self.max_copy {
            let why = format!(
                "not compacted: {:.1} GB in use would keep it locked too long; `VACUUM` it by \
                 hand with no devin running",
                copy as f64 / 1e9
            );
            rep.keep(db.display().to_string(), free, Keep::plain(why));
            return Ok(());
        }
        let has = |dir: &Path, need: u64| (self.fs)(dir).is_some_and(|(_, f, _)| f >= need);
        // Twice beside the database, as the temp file may be on the same disk.
        let beside = crate::sweep::floor_line().saturating_add(copy.saturating_mul(2));
        if !has(db, beside) || !sqlite_temp().is_some_and(|t| has(&t, copy)) {
            let why = format!(
                "not compacted: the copy of {:.1} GB has no room",
                copy as f64 / 1e9
            );
            rep.keep(db.display().to_string(), free, Keep::plain(why));
            return Ok(());
        }
        let before = size();
        // Looked at again right before the write.
        if running() {
            return Ok(());
        }
        let interrupt = conn.get_interrupt_handle();
        let (done, waits) = std::sync::mpsc::channel::<()>();
        let limit = self.limit;
        let ran = std::thread::scope(|s| {
            s.spawn(move || {
                let mut wait = limit;
                // Again and again: an interrupt between two statements is forgotten.
                while waits.recv_timeout(wait) == Err(std::sync::mpsc::RecvTimeoutError::Timeout) {
                    interrupt.interrupt();
                    wait = Duration::from_millis(1);
                }
            });
            let ran = conn.execute_batch("vacuum");
            drop(done);
            ran
        });
        if let Err(e) = ran {
            anyhow::ensure!(
                e.sqlite_error_code() != Some(rusqlite::ErrorCode::OperationInterrupted),
                "stopped after {limit:?}"
            );
            return Err(e.into());
        }
        // The file shrinks only here. A Devin that commits meanwhile checkpoints too, and
        // SQLite then answers busy at once, so it is asked again. One that holds the log past
        // the limit leaves it to SQLite, which folds it in later.
        conn.busy_timeout(VACUUM_BUSY)?;
        let asked = std::time::Instant::now();
        while conn.query_row("pragma wal_checkpoint(truncate)", [], |r| {
            r.get::<_, i64>(0)
        })? != 0
            && asked.elapsed() < limit
        {
            std::thread::sleep(Duration::from_millis(100));
        }
        let after = size();
        let freed = before.saturating_sub(after);
        rep.freed += freed;
        rep.measured += freed;
        rep.removed.push(format!(
            "free pages of {} ({:.1} GB to {:.1} GB)",
            db.display(),
            before as f64 / 1e9,
            after as f64 / 1e9
        ));
        Ok(())
    }
}

/// Whether a process runs from `dir`: its program or an argument is under it.
fn runs_from(procs: &crate::scan::Procs, dir: &Path) -> bool {
    let under = format!("{}/", dir.display());
    let exe = crate::platform::program_files()
        .iter()
        .any(|exe| exe.starts_with(dir));
    exe || procs
        .0
        .values()
        .any(|p| p.args.as_deref().is_some_and(|a| a.contains(&under)))
}

/// Remove each installed version that `current` does not name, no process runs from, and that
/// is older than `SETTLED` at `now`. With no readable `current`, nothing goes.
pub async fn sweep_versions(cli: &Path, now: SystemTime, rep: &mut crate::sweep::Report) {
    let versions = cli.join("_versions");
    let Ok(current) = std::fs::canonicalize(versions.join("current")) else {
        return;
    };
    let old: Vec<PathBuf> = std::fs::read_dir(&versions)
        .into_iter()
        .flatten()
        .flatten()
        // `current` itself is a link, not a dir.
        .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
        .filter_map(|e| std::fs::canonicalize(e.path()).ok())
        .filter(|d| *d != current)
        .filter(|d| {
            let made = std::fs::metadata(d).and_then(|m| m.modified());
            made.is_ok_and(|m| now.duration_since(m).is_ok_and(|age| age >= SETTLED))
        })
        .collect();
    if old.is_empty() {
        return;
    }
    let procs = crate::scan::Procs::read();
    for dir in old {
        if runs_from(&procs, &dir) {
            continue;
        }
        let path = dir.display().to_string();
        match crate::cache::remove_unused(&dir).await {
            Ok(Some(f)) => {
                rep.freed += f.bytes;
                rep.removed
                    .push(format!("{path} ({:.1} GB)", f.bytes as f64 / 1e9));
            }
            Ok(None) => {}
            Err(e) => eprintln!("agent-fleet host: devin version {path} kept: {e}"),
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::program::devin::cli_under;

    /// The columns of Devin's table this module reads. Never dropped: tests share one.
    pub(crate) fn test_db(cli: &Path) -> rusqlite::Connection {
        let db = rusqlite::Connection::open(cli.join("sessions.db")).unwrap();
        db.execute_batch(
            "create table if not exists sessions (id text primary key,
               working_directory text not null, created_at integer not null,
               last_activity_at integer not null);",
        )
        .unwrap();
        db
    }

    #[test]
    fn only_a_devin_profiles_sessions_of_its_tree_since_the_spawn() {
        let dir = tempfile::tempdir().unwrap();
        let cli = cli_dir().unwrap();
        std::fs::create_dir_all(&cli).unwrap();
        let db = test_db(&cli);
        let wt = dir.path().to_string_lossy().into_owned();
        let since = Utc::now();
        let t = since.timestamp();
        for (id, at, cwd) in [
            ("mine", t + 5, wt.as_str()),
            ("before", t - 5, wt.as_str()),
            ("elsewhere", t + 5, "/other"),
        ] {
            db.execute(
                "insert or replace into sessions values (?1, ?2, ?3, ?3)",
                rusqlite::params![id, cwd, at],
            )
            .unwrap();
        }
        let cfg = crate::fleet_config::FleetConfig::parse(
            "session = \"s\"\nbrief = \"b.md\"\n[profiles.d]\nkind = \"devin\"\n\
             [profiles.c]\nkind = \"claude\"\n[[rules]]\nprofile = \"d\"\n",
        )
        .unwrap();
        let spawn = |profile: &str, in_place: bool| {
            let req = serde_json::from_value(serde_json::json!({
                "name": "dv", "agent": "agent:h/s/dv", "host": "h", "session": "s",
                "repo": "o/r", "branch": "b", "profile": profile, "brief": "x", "why": "t",
                "in_place": in_place
            }))
            .unwrap();
            crate::state::Spawn::requested(req, "agent:h/s/lead".into(), "p".into(), since)
        };
        assert_eq!(sessions_of(&cfg, Some(&spawn("d", false)), &wt), ["mine"]);
        assert!(sessions_of(&cfg, Some(&spawn("c", false)), &wt).is_empty());
        assert!(sessions_of(&cfg, Some(&spawn("d", true)), &wt).is_empty());
        assert!(sessions_of(&cfg, None, &wt).is_empty());
        let mut adopted = spawn("d", false);
        adopted.adopted = true;
        assert!(sessions_of(&cfg, Some(&adopted), &wt).is_empty());
    }

    #[test]
    fn devins_dirs_follow_xdg_on_every_system() {
        let home = Path::new("/h");
        for (default, want) in [
            (".local/share", "/h/.local/share/devin/cli"),
            (".cache", "/h/.cache/devin/cli"),
        ] {
            assert_eq!(cli_under(home, None, default), Path::new(want));
            assert_eq!(
                cli_under(home, Some("rel".into()), default),
                Path::new(want)
            );
            assert_eq!(
                cli_under(home, Some("/x".into()), default),
                Path::new("/x/devin/cli")
            );
        }
        // #1467: the logs and the quota cache are read from there.
        let logs = cli_dir().map(|d| d.join("logs"));
        assert_eq!(crate::quota::devin_logs(), logs);
    }

    #[test]
    fn a_devin_rm_that_waits_is_cut_off_and_an_exit_is_named() {
        let dir = tempfile::tempdir().unwrap();
        let script = |name: &str, body: &str| {
            let p = dir.path().join(name);
            crate::write_script(&p, &format!("#!/bin/sh\n{body}\n"));
            p
        };
        // `cat` ends at once on `/dev/null`; the sleep is a prompt that never comes back.
        let asks = script("asks", "cat\nsleep 600");
        let t = std::time::Instant::now();
        let ended = rm(&asks, "s", Duration::from_millis(500)).unwrap_err();
        assert!(ended.is::<crate::kill::TimedOut>());
        let ended = ended.to_string();
        assert!(ended.contains("timed out"), "{ended}");
        assert!(t.elapsed() < Duration::from_secs(20), "{:?}", t.elapsed());
        let fails = script("fails", "echo no such session >&2; exit 3");
        let ended = rm(&fails, "s", RM_LIMIT);
        assert_eq!(
            ended.unwrap_err().to_string(),
            "exit status: 3: no such session"
        );
    }

    /// A `cli` dir with a fake `devin` that runs `body` and the sessions `ids`, each noted.
    fn queued(body: &str, ids: &[&str]) -> (tempfile::TempDir, rusqlite::Connection) {
        let dir = tempfile::tempdir().unwrap();
        let cli = dir.path();
        let bin = cli.join("_versions/current/bin");
        std::fs::create_dir_all(&bin).unwrap();
        crate::write_script(&bin.join("devin"), &format!("#!/bin/sh\n{body}\n"));
        let db = test_db(cli);
        std::fs::create_dir(cli.join(QUEUE)).unwrap();
        for id in ids {
            db.execute("insert into sessions values (?1, '/wt', 1, 2)", [id])
                .unwrap();
            let now = mark(&cli.join("sessions.db"), id).unwrap().unwrap();
            std::fs::write(cli.join(QUEUE).join(id), now).unwrap();
        }
        (dir, db)
    }

    fn procs(args: &str) -> crate::scan::Procs {
        let proc = crate::platform::Proc {
            name: "devin".into(),
            args: Some(args.into()),
            ..Default::default()
        };
        crate::scan::Procs([(1, proc)].into())
    }

    fn swept(cli: &Path, args: &str) -> crate::sweep::Report {
        let mut rep = crate::sweep::Report::default();
        sweep_queue(cli, &procs(args), Duration::from_secs(2), &mut rep);
        rep.removed.sort();
        rep.kept.sort_by(|a, b| a.0.cmp(&b.0));
        rep
    }

    fn still_queued(cli: &Path) -> Vec<String> {
        let mut ids: Vec<String> = std::fs::read_dir(cli.join(QUEUE))
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        ids.sort();
        ids
    }

    /// #2439: a queued session is deleted with `--force`; a failed one stays queued and is
    /// named; one the database no longer holds leaves the queue.
    #[test]
    fn the_sweep_retries_a_queued_session_and_names_a_failure() {
        // Like Devin 3000.11: no deletion without `--force`.
        let (dir, _db) = queued(
            "[ \"$2\" = --force ] || exit 2\n[ \"$3\" = ok ] || { echo locked >&2; exit 1; }",
            &["ok", "stuck"],
        );
        let cli = dir.path();
        std::fs::write(cli.join(QUEUE).join("deleted-by-hand"), "").unwrap();
        let rep = swept(cli, "devin");
        assert_eq!(
            rep.removed,
            ["devin session deleted-by-hand", "devin session ok"]
        );
        assert_eq!(rep.kept.len(), 1, "{:?}", rep.kept);
        assert_eq!(rep.kept[0].0, "devin session stuck");
        assert!(rep.kept[0].2.to_string().contains("locked"));
        assert_eq!(still_queued(cli), ["stuck"]);
    }

    /// A session used or moved since its note, or one whose note says nothing, is somebody's.
    #[test]
    fn a_session_changed_since_it_was_noted_is_kept_and_named_once() {
        let (dir, db) = queued("exit 9", &["used", "moved", "unknown"]);
        let cli = dir.path();
        db.execute_batch(
            "update sessions set last_activity_at = 3 where id = 'used';
             update sessions set working_directory = '/other' where id = 'moved';",
        )
        .unwrap();
        std::fs::write(cli.join(QUEUE).join("unknown"), "").unwrap();
        let rep = swept(cli, "devin");
        let why: Vec<String> = rep.kept.iter().map(|k| k.2.to_string()).collect();
        assert_eq!(why.len(), 3, "{why:?}");
        assert!(why[0].contains("used since"), "{why:?}");
        assert!(why[1].contains("not known"), "{why:?}");
        assert!(why[2].contains("used since"), "{why:?}");
        assert!(still_queued(cli).is_empty());
        assert!(swept(cli, "devin").empty());
    }

    /// A Devin whose table lacks what the note compares: kept and named, never deleted.
    #[test]
    fn a_database_without_the_column_deletes_nothing() {
        let (dir, db) = queued("exit 0", &["mine"]);
        db.execute_batch("alter table sessions drop column last_activity_at")
            .unwrap();
        let rep = swept(dir.path(), "devin");
        assert!(rep.removed.is_empty(), "{rep:?}");
        assert!(
            rep.kept[0].2.to_string().contains("cannot be told"),
            "{rep:?}"
        );
        assert!(still_queued(dir.path()).is_empty());
    }

    #[test]
    fn a_session_a_devin_may_run_on_is_kept() {
        for (args, why) in [
            ("devin --resume mine", "runs on it"),
            ("devin --resume=mine", "runs on it"),
            ("devin -r", "does not name"),
        ] {
            let (dir, _db) = queued("exit 9", &["mine"]);
            let rep = swept(dir.path(), args);
            assert!(rep.kept[0].2.to_string().contains(why), "{args}: {rep:?}");
            assert!(still_queued(dir.path()).is_empty());
        }
        let (dir, _db) = queued("exit 0", &["mine"]);
        let rep = swept(dir.path(), "devin --resume another");
        assert_eq!(rep.removed, ["devin session mine"]);
    }

    #[test]
    fn a_hanging_devin_is_tried_once_a_sweep() {
        let (dir, _db) = queued("sleep 600", &["a", "b", "c"]);
        let t = std::time::Instant::now();
        let rep = swept(dir.path(), "devin");
        assert!(t.elapsed() < Duration::from_secs(5), "{:?}", t.elapsed());
        assert_eq!(rep.kept.len(), 1, "{rep:?}");
        assert_eq!(still_queued(dir.path()), ["a", "b", "c"]);
    }

    #[test]
    fn an_id_that_is_a_path_or_a_flag_is_refused() {
        for id in ["", "..", "a/b", "-rf", "--all"] {
            assert!(!plain(id), "{id}");
        }
        assert!(plain("bright-cockroach"));
    }

    /// A database in WAL mode with 100 kB in use and `gone` bytes of deleted rows.
    fn bloated(dir: &Path, gone: u64) -> PathBuf {
        let db = dir.join("sessions.db");
        let conn = rusqlite::Connection::open(&db).unwrap();
        conn.execute_batch(&format!(
            "pragma journal_mode = wal;
             create table kept (x blob);
             create table gone (x blob);
             insert into kept values (zeroblob(100000));
             insert into gone values (zeroblob({gone}));
             delete from gone;"
        ))
        .unwrap();
        db
    }

    fn roomy(_: &Path) -> Option<(u64, u64, u64)> {
        Some((0, u64::MAX, u64::MAX))
    }

    fn full(_: &Path) -> Option<(u64, u64, u64)> {
        Some((0, crate::sweep::floor_line(), u64::MAX))
    }

    const ANY: Vacuum = Vacuum {
        min: 1,
        max_copy: u64::MAX,
        limit: Duration::from_secs(60),
        fs: roomy,
    };

    fn compact(vacuum: Vacuum, db: &Path, running: impl Fn() -> bool) -> crate::sweep::Report {
        let mut rep = crate::sweep::Report::default();
        vacuum.run(db, running, &mut rep);
        rep
    }

    #[test]
    fn the_database_is_compacted_only_idle_and_with_room() {
        let dir = tempfile::tempdir().unwrap();
        let db = bloated(dir.path(), 4_000_000);
        let was = std::fs::read(&db).unwrap();
        assert!(compact(ANY, &db, || true).empty(), "a devin runs");
        let much = Vacuum {
            min: u64::MAX,
            ..ANY
        };
        assert!(compact(much, &db, || false).empty(), "too little");
        // One that starts between the two looks.
        let looks = std::cell::Cell::new(0);
        assert!(compact(ANY, &db, || looks.replace(looks.get() + 1) > 0).empty());
        let big = compact(Vacuum { max_copy: 1, ..ANY }, &db, || false);
        assert!(big.kept[0].2.to_string().contains("by hand"), "{big:?}");
        let short = compact(Vacuum { fs: full, ..ANY }, &db, || false);
        assert!(short.kept[0].2.to_string().contains("no room"), "{short:?}");
        // A writer holds its lock: refused, and said.
        let held = rusqlite::Connection::open(&db).unwrap();
        held.execute_batch("begin immediate").unwrap();
        let busy = compact(ANY, &db, || false);
        assert!(busy.kept[0].2.to_string().contains("locked"), "{busy:?}");
        drop(held);
        assert_eq!(std::fs::read(&db).unwrap(), was, "left as it was");
        let done = compact(ANY, &db, || false);
        let now = std::fs::metadata(&db).unwrap().len();
        eprintln!("compacted: {} bytes to {now}", was.len());
        assert!(done.freed > 3_000_000, "{done:?}");
        assert!(now < was.len() as u64 / 10, "{now}");
    }

    #[test]
    fn a_compaction_past_its_limit_leaves_the_database_as_it_was() {
        let dir = tempfile::tempdir().unwrap();
        let db = bloated(dir.path(), 4_000_000);
        let conn = rusqlite::Connection::open(&db).unwrap();
        conn.execute_batch(
            "with recursive n(i) as (select 1 union all select i + 1 from n where i < 200000)
             insert into kept select zeroblob(200) from n;
             insert into gone values (zeroblob(4000000));
             delete from gone;",
        )
        .unwrap();
        drop(conn);
        let was = std::fs::read(&db).unwrap();
        let none = Vacuum {
            limit: Duration::ZERO,
            ..ANY
        };
        let rep = compact(none, &db, || false);
        assert!(
            rep.kept[0].2.to_string().contains("stopped after"),
            "{rep:?}"
        );
        assert_eq!(rep.freed, 0);
        assert_eq!(std::fs::read(&db).unwrap(), was);
    }

    #[test]
    fn a_database_that_is_absent_or_unknown_to_sqlite_is_left() {
        let dir = tempfile::tempdir().unwrap();
        let absent = dir.path().join("none.db");
        assert!(compact(ANY, &absent, || false).empty());
        assert!(!absent.exists(), "never made");
        let db = bloated(dir.path(), 4_000_000);
        let conn = rusqlite::Connection::open(&db).unwrap();
        conn.execute_batch(
            "pragma writable_schema = on;
             insert into sqlite_schema values
               ('table', 'v', 'v', 0, 'CREATE VIRTUAL TABLE v USING nosuch(x)');",
        )
        .unwrap();
        drop(conn);
        let was = std::fs::read(&db).unwrap();
        let rep = compact(ANY, &db, || false);
        assert!(rep.kept[0].2.to_string().contains("nosuch"), "{rep:?}");
        assert_eq!(std::fs::read(&db).unwrap(), was);
    }

    #[test]
    fn a_database_whose_rows_something_may_know_by_number_is_left() {
        let compacted = |schema: &str| {
            let dir = tempfile::tempdir().unwrap();
            let db = bloated(dir.path(), 4_000_000);
            let conn = rusqlite::Connection::open(&db).unwrap();
            conn.execute_batch(schema).unwrap();
            conn.execute_batch("pragma wal_checkpoint(truncate)")
                .unwrap();
            drop(conn);
            let was = std::fs::read(&db).unwrap();
            let rep = compact(ANY, &db, || false);
            if rep.freed > 0 {
                return true;
            }
            assert!(rep.kept[0].2.to_string().contains("by number"), "{rep:?}");
            assert_eq!(std::fs::read(&db).unwrap(), was);
            false
        };
        // `kept` has no `INTEGER PRIMARY KEY`.
        for schema in [
            "create table said (body text);
             create virtual table words using fts5(body, content='said');",
            "create view numbered as select rowid from kept;",
            "create table refers (kept_rowid integer);",
            "create view numbered as select _rowid_, oid from kept;",
        ] {
            assert!(!compacted(schema), "{schema}");
        }
        // Numbers nothing can change: every table says them, or has none.
        let own = "drop table kept; drop table gone;
             create table said (id integer primary key, body text);
             create virtual table words using fts5(body, content='said', content_rowid='id');";
        assert!(compacted(&format!(
            "{own} create table big (x); insert into big values (zeroblob(4000000));
             drop table big;"
        )));
        assert!(compacted(
            "create table named (k text primary key) without rowid;"
        ));
        // `DESC` makes the key a column of its own, beside the rowid.
        assert!(!compacted(
            "create table odd (id integer primary key desc);
             create view numbered as select rowid from odd;"
        ));
    }

    /// By hand, for the longest wait the PR names: `VACUUM_GB=4 cargo test -- --ignored
    /// times_a_compaction --nocapture`. It makes its own database in the scratch dir.
    #[test]
    #[ignore = "writes gigabytes"]
    fn times_a_compaction() {
        let gb: u64 = std::env::var("VACUUM_GB").map_or(1, |v| v.parse().unwrap());
        let dir = tempfile::tempdir_in(std::env::var_os("TMPDIR").unwrap()).unwrap();
        let db = bloated(dir.path(), 100_000);
        let conn = rusqlite::Connection::open(&db).unwrap();
        conn.execute_batch("create table goes (x blob)").unwrap();
        // Half of the rows stay.
        for i in 0..gb * 1000 {
            let table = if i % 2 == 0 { "kept" } else { "goes" };
            conn.execute(
                &format!("insert into {table} values (zeroblob(1000000))"),
                [],
            )
            .unwrap();
        }
        conn.execute_batch("delete from goes; pragma wal_checkpoint(truncate)")
            .unwrap();
        drop(conn);
        let limit = std::env::var("VACUUM_SECS")
            .map_or(VACUUM_LIMIT, |v| Duration::from_secs(v.parse().unwrap()));
        let real = Vacuum {
            max_copy: VACUUM_MAX_COPY,
            limit,
            fs: crate::sweep::real_fs,
            ..ANY
        };
        // A Devin started meanwhile: it writes, and waits for as long as it takes.
        let done = std::sync::atomic::AtomicBool::new(false);
        let (took, rep, longest) = std::thread::scope(|s| {
            let writer = s.spawn(|| {
                let conn = rusqlite::Connection::open(&db).unwrap();
                conn.busy_timeout(Duration::from_secs(3600)).unwrap();
                conn.execute_batch("create table if not exists devin (x)")
                    .unwrap();
                let mut longest = Duration::ZERO;
                while !done.load(std::sync::atomic::Ordering::Relaxed) {
                    let t = std::time::Instant::now();
                    conn.execute_batch("insert into devin values (1)").unwrap();
                    longest = longest.max(t.elapsed());
                    std::thread::sleep(Duration::from_millis(50));
                }
                longest
            });
            std::thread::sleep(Duration::from_millis(500));
            let t = std::time::Instant::now();
            let rep = compact(real, &db, || false);
            let took = t.elapsed();
            done.store(true, std::sync::atomic::Ordering::Relaxed);
            (took, rep, writer.join().unwrap())
        });
        eprintln!(
            "{gb} GB, half free, limit {limit:?}: took {took:?}, longest wait of a writer \
             {longest:?}, freed {}, {:?}",
            rep.freed, rep.kept
        );
    }

    #[tokio::test]
    async fn the_sweep_keeps_the_current_version_and_one_in_use() {
        let dir = tempfile::tempdir().unwrap();
        let cli = dir.path().canonicalize().unwrap();
        let versions = cli.join("_versions");
        for v in ["1.0", "1.1", "1.2"] {
            std::fs::create_dir_all(versions.join(v).join("bin")).unwrap();
            // A builtin that waits on the pipe below: no child to outlive the shell.
            std::fs::write(versions.join(v).join("bin/devin"), "read line\n").unwrap();
        }
        std::os::unix::fs::symlink("1.2", versions.join("current")).unwrap();
        let mut running = std::process::Command::new("sh")
            .arg(versions.join("1.1/bin/devin"))
            // Closed when the test ends, however it ends: the shell then reads EOF and exits.
            .stdin(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        let mut rep = crate::sweep::Report::default();
        sweep_versions(&cli, SystemTime::now(), &mut rep).await;
        assert!(versions.join("1.0").exists(), "too new to judge");
        sweep_versions(&cli, SystemTime::now() + 2 * SETTLED, &mut rep).await;
        running.kill().unwrap();
        running.wait().unwrap();
        assert!(!versions.join("1.0").exists(), "{:?}", rep.removed);
        assert!(versions.join("1.1").exists(), "a process runs from it");
        assert!(versions.join("1.2").exists(), "current");
    }
}
