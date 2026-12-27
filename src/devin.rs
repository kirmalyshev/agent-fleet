//! What Devin leaves on a host (#1452): a session per agent in the CLI's one database, and
//! every installed version beside the current one. A retire deletes the agent's sessions with
//! `devin rm --force`; the sweep retries one that failed (#2439) and removes the versions
//! nothing uses. The database is only read.

use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use chrono::{DateTime, Utc};

use crate::program::account::{Sessions, sessions_of as sessions_kept};
pub(crate) use crate::program::devin::cli_dir;
use crate::sweep::Keep;

/// How long one `devin rm` may run.
const RM_LIMIT: Duration = Duration::from_secs(30);

/// The dir under `cli_dir` of the sessions still to delete, one empty file named by each id.
/// A retire notes them before it asks Devin, so a failure or a restart loses none.
const QUEUE: &str = "agent-fleet-rm";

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
/// the retire is done whatever Devin says. What stays queued, the sweep retries and reports.
pub fn remove_sessions(ids: &[String]) {
    let Some(cli) = cli_dir().filter(|_| !ids.is_empty()) else {
        return;
    };
    let queue = cli.join(QUEUE);
    for id in ids {
        let noted =
            std::fs::create_dir_all(&queue).and_then(|()| std::fs::write(queue.join(id), ""));
        if let Err(e) = noted {
            eprintln!("agent-fleet: devin session {id} not noted for a retry: {e}");
        }
    }
    let ids = ids.to_vec();
    tokio::task::spawn_blocking(move || {
        for id in ids {
            match delete(&cli, &id) {
                Ok(()) => eprintln!("agent-fleet: devin session {id} deleted"),
                Err(why) => eprintln!("agent-fleet: devin rm {id}: {why}"),
            }
        }
    });
}

/// Delete one queued session. It leaves the queue once Devin deleted it, or once the database
/// no longer holds it.
fn delete(cli: &Path, id: &str) -> Result<(), String> {
    // The installed CLI first: a service's PATH may not have it.
    let installed = cli.join("_versions/current/bin/devin");
    let bin = Some(installed)
        .filter(|p| p.is_file())
        .unwrap_or_else(|| "devin".into());
    let ran = rm(&bin, id, RM_LIMIT);
    if let Err(why) = ran
        && !gone(&cli.join("sessions.db"), id)
    {
        return Err(why);
    }
    let _ = std::fs::remove_file(cli.join(QUEUE).join(id));
    Ok(())
}

/// Whether there is no database, or it was read and holds no session `id`.
fn gone(db: &Path, id: &str) -> bool {
    if matches!(db.try_exists(), Ok(false)) {
        return true;
    }
    let held = || -> rusqlite::Result<bool> {
        let conn =
            rusqlite::Connection::open_with_flags(db, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        conn.prepare("select 1 from sessions where id = ?1")?
            .exists([id])
    };
    matches!(held(), Ok(false))
}

/// How one `devin rm --force` ended: without `--force` it asks for a confirmation. Its stdin is
/// `/dev/null`; past `limit` its process group is killed.
fn rm(bin: &Path, id: &str, limit: Duration) -> Result<(), String> {
    let mut c = std::process::Command::new(bin);
    c.args(["rm", "--force", id]);
    match crate::kill::limited_sync(c, limit) {
        Ok(out) if out.status.success() => Ok(()),
        Ok(out) => Err(format!(
            "{}: {}",
            out.status,
            String::from_utf8_lossy(&out.stderr).trim()
        )),
        Err(e) => Err(format!("{e:#}")),
    }
}

/// Delete what is still queued, naming each failure in the report.
pub async fn sweep_sessions(cli: &Path, rep: &mut crate::sweep::Report) {
    let dir = cli.to_path_buf();
    let done = tokio::task::spawn_blocking(move || {
        let mut rep = crate::sweep::Report::default();
        for e in std::fs::read_dir(dir.join(QUEUE))
            .into_iter()
            .flatten()
            .flatten()
        {
            let id = e.file_name().to_string_lossy().into_owned();
            match delete(&dir, &id) {
                Ok(()) => rep.removed.push(format!("devin session {id}")),
                Err(why) => rep.keep(
                    format!("devin session {id}"),
                    0,
                    Keep::problem(format!("devin rm failed: {why}")),
                ),
            }
        }
        rep
    })
    .await;
    match done {
        Ok(done) => rep.absorb(done),
        Err(e) => eprintln!("agent-fleet host: devin sessions not swept: {e}"),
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
mod tests {
    use super::*;
    use crate::program::devin::cli_under;

    #[test]
    fn only_a_devin_profiles_sessions_of_its_tree_since_the_spawn() {
        let dir = tempfile::tempdir().unwrap();
        let cli = cli_dir().unwrap();
        std::fs::create_dir_all(&cli).unwrap();
        let db = rusqlite::Connection::open(cli.join("sessions.db")).unwrap();
        db.execute_batch(
            "drop table if exists sessions;
             create table sessions (id text primary key, working_directory text not null,
               created_at integer not null);",
        )
        .unwrap();
        let wt = dir.path().to_string_lossy().into_owned();
        let since = Utc::now();
        let t = since.timestamp();
        for (id, at, cwd) in [
            ("mine", t + 5, wt.as_str()),
            ("before", t - 5, wt.as_str()),
            ("elsewhere", t + 5, "/other"),
        ] {
            db.execute(
                "insert into sessions values (?1, ?2, ?3)",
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
        assert!(ended.contains("timed out"), "{ended}");
        assert!(t.elapsed() < Duration::from_secs(20), "{:?}", t.elapsed());
        let fails = script("fails", "echo no such session >&2; exit 3");
        let ended = rm(&fails, "s", RM_LIMIT);
        assert_eq!(ended, Err("exit status: 3: no such session".into()));
    }

    /// #2439: a queued session is deleted with `--force`; a failed one stays queued and is
    /// named; one the database no longer holds leaves the queue.
    #[tokio::test]
    async fn the_sweep_retries_a_queued_session_and_names_a_failure() {
        let dir = tempfile::tempdir().unwrap();
        let cli = dir.path();
        let bin = cli.join("_versions/current/bin");
        std::fs::create_dir_all(&bin).unwrap();
        // Like Devin 3000.11: no deletion without `--force`.
        crate::write_script(
            &bin.join("devin"),
            "#!/bin/sh\n[ \"$2\" = --force ] || exit 2\n[ \"$3\" = ok ] || { echo locked >&2; exit 1; }\n",
        );
        let db = rusqlite::Connection::open(cli.join("sessions.db")).unwrap();
        db.execute_batch(
            "create table sessions (id text primary key);
             insert into sessions values ('ok'), ('stuck');",
        )
        .unwrap();
        std::fs::create_dir(cli.join(QUEUE)).unwrap();
        for id in ["ok", "stuck", "deleted-by-hand"] {
            std::fs::write(cli.join(QUEUE).join(id), "").unwrap();
        }
        let mut rep = crate::sweep::Report::default();
        sweep_sessions(cli, &mut rep).await;
        rep.removed.sort();
        assert_eq!(
            rep.removed,
            ["devin session deleted-by-hand", "devin session ok"]
        );
        assert_eq!(rep.kept.len(), 1, "{:?}", rep.kept);
        assert_eq!(rep.kept[0].0, "devin session stuck");
        assert!(rep.kept[0].2.to_string().contains("locked"));
        let queued: Vec<_> = std::fs::read_dir(cli.join(QUEUE))
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(queued, ["stuck"]);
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
