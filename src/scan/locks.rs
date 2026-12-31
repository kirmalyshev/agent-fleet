//! A lock directory the host reports as a resource (`agent-fleet host --lock`): its holder and
//! waiters as seats, the diff between two reads, and the processes a dead owner left under it.

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::path::Path;

use chrono::{DateTime, TimeDelta, Utc};

use super::{Proc, Procs, alive, inside, line, mtime, real, started_of};
use crate::platform::started_beside_files;

/// A lock as the host reads it: who holds it and who queues for it, oldest first.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Lock {
    pub holder: Option<Seat>,
    pub waiting: Vec<Seat>,
}

/// #649's `Seat`: the one state a (resource, pid, started) triple can sit in — `Holding`
/// or `Waiting` — as the host reads it. `started` tells the process of an attempt from a
/// later one that reused its pid; the diff keys a seat on (pid, started, since), so a
/// release and re-take between two reads is a new seat, not an invisible none-change.
/// `cwd` is what the lock says; the host asks the process when it does not.
#[derive(Debug, Clone, PartialEq)]
pub enum Seat {
    Holding {
        pid: u32,
        started: Option<DateTime<Utc>>,
        cwd: Option<String>,
        scope: Option<String>,
        since: DateTime<Utc>,
    },
    Waiting {
        pid: u32,
        started: Option<DateTime<Utc>>,
        cwd: Option<String>,
        scope: Option<String>,
        since: DateTime<Utc>,
    },
}

impl Seat {
    pub fn pid(&self) -> u32 {
        match self {
            Seat::Holding { pid, .. } | Seat::Waiting { pid, .. } => *pid,
        }
    }

    pub fn started(&self) -> Option<DateTime<Utc>> {
        match self {
            Seat::Holding { started, .. } | Seat::Waiting { started, .. } => *started,
        }
    }

    pub fn since(&self) -> DateTime<Utc> {
        match self {
            Seat::Holding { since, .. } | Seat::Waiting { since, .. } => *since,
        }
    }

    pub fn cwd(&self) -> Option<&str> {
        match self {
            Seat::Holding { cwd, .. } | Seat::Waiting { cwd, .. } => cwd.as_deref(),
        }
    }

    pub fn scope(&self) -> Option<&str> {
        match self {
            Seat::Holding { scope, .. } | Seat::Waiting { scope, .. } => scope.as_deref(),
        }
    }

    /// What `lock_changes` diffs on: a different process under one pid, or the same
    /// process taking the lock again, is a different seat.
    pub(crate) fn key(&self) -> (u32, Option<DateTime<Utc>>, DateTime<Utc>) {
        (self.pid(), self.started(), self.since())
    }
}

/// What a lock's file says of the process now under the pid it names. A reused pid is another
/// process: `Stranger`. Doubt has a word of its own: it holds the lock and stops nobody.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Claim {
    Ours,
    Stranger,
    Unknown,
}

/// How long after the file a process has to have started to be somebody else for certain.
const REUSED_AFTER: TimeDelta = TimeDelta::seconds(2);

/// How a process's start is read, to set beside the time of a file.
type StartOf<'a> = &'a dyn Fn(u32) -> Option<DateTime<Utc>>;

/// A process that started after the file that names its pid was written did not write it.
/// ponytail: a file keeps the clock of when it was written, so after the wall clock goes back
/// a stranger that starts within that step can read as `Ours`. A file from the future shows
/// the step while it lasts.
fn claim_by_time(
    started: Option<DateTime<Utc>>,
    written: Option<DateTime<Utc>>,
    now: DateTime<Utc>,
) -> Claim {
    match (started, written) {
        (Some(started), Some(written)) if written <= now => {
            if started <= written {
                Claim::Ours
            } else if started - written > REUSED_AFTER {
                Claim::Stranger
            } else {
                Claim::Unknown
            }
        }
        _ => Claim::Unknown,
    }
}

/// Whether the process now under `pid` wrote the file of the time `written`; `None`: no process
/// has that number.
pub(crate) fn wrote_file(pid: u32, written: Option<DateTime<Utc>>) -> Option<Claim> {
    alive(pid).then(|| claim_by_time(started_beside_files(pid), written, Utc::now()))
}

/// The start a `running/<pid>` mark (the heavy queue's layout) recorded pins the attempt, to
/// the second. `None` with no mark.
fn claim_by_mark(dir: &Path, pid: u32) -> Option<Claim> {
    let was = line(&dir.join("running").join(pid.to_string()), 3)?;
    let was: i64 = was.parse().ok()?;
    Some(match started_of(pid) {
        Some(now) if now.timestamp() == was => Claim::Ours,
        Some(_) => Claim::Stranger,
        None => Claim::Unknown,
    })
}

/// `name` is the file in `dir` that names `pid`. A mark decides alone.
fn claim(dir: &Path, name: &str, pid: u32, started: StartOf) -> Claim {
    claim_by_mark(dir, pid)
        .unwrap_or_else(|| claim_by_time(started(pid), mtime(&dir.join(name)), Utc::now()))
}

/// A lock directory, held while it exists. The holder's seat names the live pid of `owner`,
/// else of `pid`: a dead `owner` is no holder while the `pid` file's process lives, and a
/// process that started after the file was written (`Claim`) is none either. `cwd` and `scope`
/// files describe the holder. Waiters are files in `<dir>.waiting/`, named
/// `<unix seconds>.<pid>`, with the pid, scope and cwd on their first three lines and, when
/// written, the process start on the fourth. A waiter whose process is gone, or is not the one
/// that started then, does not count.
pub fn read_lock(dir: &Path) -> Lock {
    read_lock_with(dir, &started_beside_files)
}

fn read_lock_with(dir: &Path, started: StartOf) -> Lock {
    let file = |name: &str| dir.join(name);
    let pid_in = |name: &str| line(&file(name), 0).and_then(|l| l.parse::<u32>().ok());
    // A pid alone proves little once it can be reused.
    let holds =
        |name: &str, pid: u32| alive(pid) && claim(dir, name, pid, started) != Claim::Stranger;
    let (owner, pid) = (pid_in("owner"), pid_in("pid"));
    let holder = if owner.is_some_and(|p| holds("owner", p)) {
        let pid = owner.unwrap_or(0);
        Some(Seat::Holding {
            pid,
            started: started_of(pid),
            cwd: line(&file("cwd"), 0),
            scope: line(&file("scope"), 0),
            since: mtime(&file("owner")).unwrap_or_else(Utc::now),
        })
    } else if pid.is_some_and(|p| holds("pid", p)) {
        let pid = pid.unwrap_or(0);
        Some(Seat::Holding {
            pid,
            started: started_of(pid),
            cwd: line(&file("cwd"), 0),
            scope: line(&file("scope"), 0),
            since: mtime(&file("pid")).unwrap_or_else(Utc::now),
        })
    } else {
        None
    };
    let mut queue = dir.as_os_str().to_owned();
    queue.push(".waiting");
    let mut waiting: Vec<Seat> = std::fs::read_dir(Path::new(&queue))
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| {
            let p = e.path();
            let pid: u32 = line(&p, 0)?.parse().ok()?;
            let since = e
                .file_name()
                .to_str()
                .and_then(|n| n.split('.').next()?.parse::<i64>().ok())
                .and_then(|t| DateTime::from_timestamp(t, 0))
                .or_else(|| mtime(&p))?;
            // A ticket with a recorded start (the 4th line) binds the process attempt: a
            // reused pid started at another time is not the waiter. No record: aliveness.
            let was = line(&p, 3).and_then(|s| s.parse::<i64>().ok());
            let same = was.is_none_or(|w| started_of(pid).is_some_and(|n| n.timestamp() == w));
            (alive(pid) && same).then(|| Seat::Waiting {
                pid,
                started: started_of(pid),
                scope: line(&p, 1),
                cwd: line(&p, 2),
                since,
            })
        })
        .collect();
    waiting.sort_by_key(|w| (w.since(), w.pid()));
    Lock { holder, waiting }
}

/// The time of the newest of the lock's own files. `None` where one that is there does not
/// tell its time.
fn newest_file(dir: &Path) -> Option<DateTime<Utc>> {
    let mut newest = None;
    for name in ["owner", "pid", "pgid"] {
        match std::fs::metadata(dir.join(name)) {
            Ok(m) => newest = newest.max(Some(m.modified().ok()?.into())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(_) => return None,
        }
    }
    newest
}

/// Whether the living process under the owner's pid may be stopped past: a stranger only if it
/// started after every file of the lock. A clock that stepped forward between two of them
/// moves the owner's start past the older one, and not past one written since.
fn claim_on_owner(dir: &Path, owner: u32, started: StartOf) -> Claim {
    claim_by_mark(dir, owner)
        .unwrap_or_else(|| claim_by_time(started(owner), newest_file(dir), Utc::now()))
}

/// The pids orphaned under a held lock: the recorded `pid` holder alive under init while
/// `owner` names a dead process — nobody's pane could have started it — plus everything still
/// parented into a proved pid, and the members of the lock's recorded `pgid` group under init.
/// The host stops what this names, so each step needs proof. The holder is the process its
/// file names (`Claim::Ours`), and the group is the recorded one: the holder is in it now, or
/// its leader lives and is the one the `pgid` file names. The system gives a group's number to
/// nobody else while a member lives, but with neither a reused number looks the same; then a
/// member is taken only if it runs in the lock's work folder. The tool list does not apply,
/// and neither does an age or device check: an owner that exits normally releases the lock
/// first.
pub fn lock_orphan(dir: &Path, procs: &Procs) -> Vec<u32> {
    let home = std::env::var("HOME").ok();
    lock_orphan_with(dir, procs, &started_beside_files, home.as_deref())
}

/// The folder the lock's `cwd` file names, resolved. `None` with none, or where it tells too
/// little apart: a relative path, `/`, a home folder or a folder above one.
fn work_folder(dir: &Path, home: Option<&str>) -> Option<String> {
    let folder = real(&line(&dir.join("cwd"), 0)?);
    let home = real(home?);
    let (at, home) = (Path::new(&folder), Path::new(&home));
    let broad = !at.is_absolute()
        || at.parent().is_none()
        || home.starts_with(at)
        || at.parent() == home.parent()
        || at == Path::new("/root");
    (!broad).then_some(folder)
}

fn lock_orphan_with(dir: &Path, procs: &Procs, started: StartOf, home: Option<&str>) -> Vec<u32> {
    let pid_in = |name: &str| line(&dir.join(name), 0).and_then(|l| l.parse::<u32>().ok());
    let mut out = Vec::new();
    let Some(owner) = pid_in("owner") else {
        return out;
    };
    if alive(owner) && claim_on_owner(dir, owner, started) != Claim::Stranger {
        return out;
    }
    let Some(pid) = pid_in("pid") else {
        return out;
    };
    if procs.0.get(&pid).is_none_or(|p| p.ppid != 1)
        || claim(dir, "pid", pid, started) != Claim::Ours
    {
        return out;
    }
    let mut proved: HashSet<u32> = [pid].into_iter().collect();
    let group = pid_in("pgid");
    let recorded = group.is_some_and(|g| {
        let in_it = |p: u32| procs.0.get(&p).is_some_and(|p| p.pgid == Some(g));
        in_it(pid) || (in_it(g) && claim(dir, "pgid", g, started) == Claim::Ours)
    });
    let folder = work_folder(dir, home);
    let works_there = |p: &Proc| {
        let at = p.cwd.as_deref().map(real);
        at.zip(folder.as_deref())
            .is_some_and(|(at, folder)| inside(&at, folder))
    };
    loop {
        let new: Vec<u32> = procs
            .0
            .iter()
            .filter(|(k, p)| {
                let member = p.ppid == 1 && group.is_some_and(|g| p.pgid == Some(g));
                !proved.contains(*k)
                    && (proved.contains(&p.ppid) || (member && (recorded || works_there(p))))
            })
            .map(|(&k, _)| k)
            .collect();
        if new.is_empty() {
            break;
        }
        proved.extend(new);
    }
    out.extend(proved);
    out.sort_unstable();
    out
}

/// Free a lock whose recorded `owner` and `pid` are both named and neither still holds it
/// (dead, or a reused pid by its `running` mark): the files that make it held go, then the
/// directory if nothing else is in it. A lock with a live holder, or without both pids
/// recorded, is left alone. A file's time is no ground to delete on: a clock that stepped
/// forward would make a live holder a stranger. True when the directory is gone.
pub fn release_dead(dir: &Path) -> bool {
    let pid_in = |name: &str| line(&dir.join(name), 0).and_then(|l| l.parse::<u32>().ok());
    let (Some(owner), Some(pid)) = (pid_in("owner"), pid_in("pid")) else {
        return false;
    };
    let holds = |pid| alive(pid) && claim_by_mark(dir, pid) != Some(Claim::Stranger);
    if holds(owner) || holds(pid) {
        return false;
    }
    for f in ["owner", "pid", "pgid", "cwd", "scope"] {
        let _ = std::fs::remove_file(dir.join(f));
    }
    // ponytail: a `running/` mark keeps the dir (remove_dir refuses a non-empty one).
    std::fs::remove_dir(dir).is_ok()
}

/// How a lock changed since it was last read, as seat moves: who let go (`Released`
/// names the earlier seat), who took it, who joined the queue. `before: None` is the
/// first read, which owes a full release ahead of what it found.
#[derive(Debug, PartialEq)]
pub enum LockChange<'a> {
    ReleasedAll,
    Released(&'a Seat),
    Taken(&'a Seat),
    Waiting(&'a Seat),
}

pub fn lock_changes<'a>(before: Option<&'a Lock>, now: &'a Lock) -> Vec<LockChange<'a>> {
    let mut out = Vec::new();
    let had: BTreeMap<_, &Seat> = match before {
        Some(b) => b
            .holder
            .iter()
            .chain(&b.waiting)
            .map(|s| (s.key(), s))
            .collect(),
        None => {
            out.push(LockChange::ReleasedAll);
            BTreeMap::new()
        }
    };
    let has: BTreeSet<_> = now
        .holder
        .iter()
        .chain(&now.waiting)
        .map(|s| s.key())
        .collect();
    out.extend(
        had.iter()
            .filter(|(k, _)| !has.contains(k))
            .map(|(_, &s)| LockChange::Released(s)),
    );
    let released: BTreeSet<u32> = out
        .iter()
        .filter_map(|c| match c {
            LockChange::Released(s) => Some(s.pid()),
            _ => None,
        })
        .collect();
    // One announce pass behind the releases, the holder first and the queue oldest-first.
    // A release of the old wire shape names neither `started` nor `since` and clears
    // every seat of its pid. While such events can still cross a mixed fleet, a pid that
    // kept a seat gets that seat announced again right behind the release — before the
    // waiters, because a take folded behind a newer queue entry of the same pid reads as
    // a late event of an earlier seat (`Hold::newer_seat_of` refuses it) and the hold is
    // lost. A re-announce of a standing seat is no grant (`key` is unchanged). Only
    // released pids earn one: a take or a queue clears the pid's waiting seats on the
    // fold too, but the standing seat's re-announce repairs the old release's wider
    // clear and otherwise folds as the same seat again.
    let holder_key = before.and_then(|b| b.holder.as_ref().map(|s| s.key()));
    let queued: BTreeSet<_> = before
        .map(|b| b.waiting.iter().map(|s| s.key()).collect())
        .unwrap_or_default();
    for s in now.holder.iter().chain(&now.waiting) {
        let fresh = match s {
            Seat::Holding { .. } => holder_key != Some(s.key()),
            Seat::Waiting { .. } => !queued.contains(&s.key()),
        };
        if !fresh && !released.contains(&s.pid()) {
            continue;
        }
        out.push(match s {
            Seat::Holding { .. } => LockChange::Taken(s),
            Seat::Waiting { .. } => LockChange::Waiting(s),
        });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scan::tests::procs;

    #[test]
    fn a_lock_reads_its_holder_and_live_waiters_and_diffs_into_changes() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("sim.lock");
        assert_eq!(read_lock(&dir), Lock::default());
        let me = std::process::id();
        std::fs::create_dir(&dir).unwrap();
        std::fs::write(dir.join("pid"), "999999999\n").unwrap();
        assert_eq!(read_lock(&dir).holder, None, "a dead holder holds nothing");
        std::fs::write(dir.join("owner"), format!("{me}\n")).unwrap();
        std::fs::write(dir.join("scope"), "e2e, 3 flows\n").unwrap();
        let q = tmp.path().join("sim.lock.waiting");
        std::fs::create_dir(&q).unwrap();
        std::fs::write(q.join("1700000000.1"), format!("{me}\nperf.sh\n/w/b\n")).unwrap();
        std::fs::write(q.join("1600000000.2"), "999999999\nghost\n").unwrap();
        let held = read_lock(&dir);
        let h = held.holder.as_ref().unwrap();
        assert_eq!(
            (h.pid(), h.scope(), h.cwd()),
            (me, Some("e2e, 3 flows"), None)
        );
        assert_eq!(
            h.started(),
            started_of(me),
            "the seat is keyed by the process's start"
        );
        assert_eq!(held.waiting.len(), 1, "the dead waiter is dropped");
        let w = &held.waiting[0];
        assert_eq!(
            (w.pid(), w.scope(), w.cwd()),
            (me, Some("perf.sh"), Some("/w/b"))
        );
        assert_eq!(w.since().timestamp(), 1_700_000_000);

        // a ticket whose recorded start is not the live process's: the pid was reused
        let now = started_of(me).unwrap().timestamp();
        std::fs::write(
            q.join("1700000001.3"),
            format!("{me}\nx\n/w\n{}\n", now - 100),
        )
        .unwrap();
        std::fs::write(q.join("1700000002.4"), format!("{me}\nx\n/w\n{now}\n")).unwrap();
        let ws = read_lock(&dir).waiting;
        assert_eq!(ws.len(), 2, "the reused-pid ticket is dropped: {ws:?}");
        std::fs::remove_file(q.join("1700000001.3")).unwrap();
        std::fs::remove_file(q.join("1700000002.4")).unwrap();

        assert_eq!(
            lock_changes(None, &held),
            vec![
                LockChange::ReleasedAll,
                LockChange::Taken(h),
                LockChange::Waiting(w)
            ]
        );
        assert!(lock_changes(Some(&held), &held).is_empty());
        let next = Lock {
            holder: Some(Seat::Holding {
                pid: 7,
                started: None,
                scope: None,
                cwd: None,
                since: w.since(),
            }),
            waiting: vec![],
        };
        assert_eq!(
            lock_changes(Some(&held), &next),
            vec![
                // The waiter and the holder are two seats of one pid: oldest first.
                LockChange::Released(w),
                LockChange::Released(h),
                LockChange::Taken(next.holder.as_ref().unwrap())
            ]
        );
        assert_eq!(
            lock_changes(Some(&next), &Lock::default()),
            vec![LockChange::Released(next.holder.as_ref().unwrap())]
        );
    }

    #[test]
    fn a_lock_with_owner_and_pid_both_dead_is_released_and_a_live_one_is_not() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("sim.lock");
        std::fs::create_dir(&dir).unwrap();
        std::fs::write(dir.join("owner"), "999999999\n").unwrap();
        assert!(!release_dead(&dir), "no pid file: not proved");
        std::fs::write(dir.join("pid"), format!("{}\n", std::process::id())).unwrap();
        assert!(!release_dead(&dir), "the pid file's process lives");
        assert!(dir.exists());
        std::fs::write(dir.join("pid"), "999999998\n").unwrap();
        assert!(release_dead(&dir));
        assert!(!dir.exists());
    }

    #[test]
    fn a_dead_owner_pid_is_no_holder_while_the_pid_files_process_lives() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("sim.lock");
        std::fs::create_dir(&dir).unwrap();
        let me = std::process::id();
        std::fs::write(dir.join("owner"), "999999999\n").unwrap();
        std::fs::write(dir.join("pid"), format!("{me}\n")).unwrap();
        let h = read_lock(&dir).holder.unwrap();
        assert_eq!(
            h.pid(),
            me,
            "the seat names the live pid, not the dead owner"
        );
    }

    #[test]
    fn a_running_mark_that_names_another_process_start_disowns_a_reused_pid() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("heavy");
        let running = dir.join("running");
        std::fs::create_dir_all(&running).unwrap();
        let mut sleeper = std::process::Command::new("sleep")
            .arg("30")
            .spawn()
            .unwrap();
        let pid = sleeper.id();
        std::fs::write(dir.join("owner"), format!("{pid}\n")).unwrap();
        // The mark pins a different start: the pid was reused since the admission.
        std::fs::write(
            running.join(pid.to_string()),
            format!("{pid}\nx\n/w\n1\n99\n"),
        )
        .unwrap();
        assert_eq!(read_lock(&dir).holder, None, "a reused pid is no holder");
        let started = started_of(pid).unwrap().timestamp();
        std::fs::write(
            running.join(pid.to_string()),
            format!("{pid}\nx\n/w\n{started}\n99\n"),
        )
        .unwrap();
        assert_eq!(
            read_lock(&dir).holder.map(|h| h.pid()),
            Some(pid),
            "its own start holds"
        );
        sleeper.kill().unwrap();
        sleeper.wait().unwrap();
    }

    #[test]
    fn the_lock_diff_treats_a_reused_pid_and_a_re_take_as_new_seats() {
        let at = |s: i64| DateTime::from_timestamp(s, 0).unwrap();
        let holding = |started, since| Seat::Holding {
            pid: 5,
            started: Some(at(started)),
            scope: None,
            cwd: None,
            since: at(since),
        };
        let waiting = |started, since| Seat::Waiting {
            pid: 5,
            started: Some(at(started)),
            scope: None,
            cwd: None,
            since: at(since),
        };
        // The process under pid 5 exited and a new one took the lock on the reused pid.
        let before = Lock {
            holder: Some(holding(10, 20)),
            waiting: vec![waiting(10, 15)],
        };
        let now = Lock {
            holder: Some(holding(30, 40)),
            waiting: vec![waiting(10, 15)],
        };
        let c = lock_changes(Some(&before), &now);
        assert_eq!(
            c,
            vec![
                LockChange::Released(before.holder.as_ref().unwrap()),
                LockChange::Taken(now.holder.as_ref().unwrap()),
                // The wire release is pid-only and clears this waiter too: it is
                // announced again right after the release.
                LockChange::Waiting(now.waiting.first().unwrap())
            ],
            "a different start under one pid is a different seat"
        );
        // The same process let go and took the lock again between two reads, and the
        // waiter is gone: releases come first, oldest seat first.
        let next = Lock {
            holder: Some(holding(30, 50)),
            waiting: vec![],
        };
        let c = lock_changes(Some(&now), &next);
        assert_eq!(
            c,
            vec![
                LockChange::Released(now.waiting.first().unwrap()),
                LockChange::Released(now.holder.as_ref().unwrap()),
                LockChange::Taken(next.holder.as_ref().unwrap()),
            ]
        );
        // A waiter that re-queued sits on a new seat. An old-shape release would clear
        // the standing holder on the wire, so it is announced again — ahead of the new
        // waiter: folded after it, the older take would be refused as a late event.
        let prev = Lock {
            holder: Some(holding(30, 50)),
            waiting: vec![waiting(10, 15)],
        };
        let next = Lock {
            holder: Some(holding(30, 50)),
            waiting: vec![waiting(10, 60)],
        };
        let c = lock_changes(Some(&prev), &next);
        assert_eq!(
            c,
            vec![
                LockChange::Released(prev.waiting.first().unwrap()),
                LockChange::Taken(next.holder.as_ref().unwrap()),
                LockChange::Waiting(next.waiting.first().unwrap()),
            ],
            "a re-queued waiter left its old seat and joined again"
        );
        // The holder's own leftover waiter file vanished under a standing holder: an
        // old-shape release would free the hold, so the surviving seat is announced
        // again right behind it.
        let prev = Lock {
            holder: Some(holding(30, 50)),
            waiting: vec![waiting(30, 45)],
        };
        let next = Lock {
            holder: Some(holding(30, 50)),
            waiting: vec![],
        };
        let c = lock_changes(Some(&prev), &next);
        assert_eq!(
            c,
            vec![
                LockChange::Released(prev.waiting.first().unwrap()),
                LockChange::Taken(next.holder.as_ref().unwrap()),
            ],
            "a pid that still has a seat is re-announced after its release"
        );
    }

    const HOME: Option<&str> = Some("/home/u");

    /// Every process is older than the files of a test.
    fn older(_: u32) -> Option<DateTime<Utc>> {
        DateTime::from_timestamp(1, 0)
    }

    /// Every process started an hour after the files of a test: a reused pid.
    fn newer(_: u32) -> Option<DateTime<Utc>> {
        Some(Utc::now() + TimeDelta::hours(1))
    }

    #[test]
    fn a_start_beside_a_file_is_ours_a_strangers_or_unknown() {
        let at = |s: i64| DateTime::from_timestamp(s, 0);
        let now = at(1000).unwrap();
        for (started, written, want) in [
            (at(100), at(100), Claim::Ours),
            (at(50), at(100), Claim::Ours),
            (at(101), at(100), Claim::Unknown),
            (at(103), at(100), Claim::Stranger),
            (None, at(100), Claim::Unknown),
            (at(50), None, Claim::Unknown),
            // Written after now: the clock went back.
            (at(50), at(1001), Claim::Unknown),
        ] {
            assert_eq!(
                claim_by_time(started, written, now),
                want,
                "{started:?} {written:?}"
            );
        }
    }

    #[test]
    fn a_stranger_under_a_reused_pid_is_neither_holder_nor_stopped() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("sim.lock");
        std::fs::create_dir(&dir).unwrap();
        let me = std::process::id();
        std::fs::write(dir.join("owner"), "999999999\n").unwrap();
        std::fs::write(dir.join("pid"), format!("{me}\n")).unwrap();
        let t = procs(&[(me, 1, me, "sh")]);
        assert_eq!(
            lock_orphan_with(&dir, &t, &older, HOME),
            vec![me],
            "the true holder"
        );
        assert!(read_lock_with(&dir, &older).holder.is_some());
        assert!(lock_orphan_with(&dir, &t, &newer, HOME).is_empty());
        assert_eq!(read_lock_with(&dir, &newer).holder, None);
        // A start nobody read: held, and nobody is stopped.
        let unread: StartOf = &|_| None;
        assert!(lock_orphan_with(&dir, &t, unread, HOME).is_empty());
        assert!(read_lock_with(&dir, unread).holder.is_some());
        assert!(!release_dead(&dir), "a live pid is not deleted on a time");
        // A stranger under the owner's pid: the owner is dead.
        std::fs::write(dir.join("owner"), format!("{me}\n")).unwrap();
        std::fs::write(dir.join("pid"), "27634\n").unwrap();
        let holder = procs(&[(27634, 1, 27634, "sh")]);
        let reused = |p: u32| if p == me { newer(p) } else { older(p) };
        assert_eq!(lock_orphan_with(&dir, &holder, &reused, HOME), vec![27634]);
    }

    /// The clock stepped forward between the two files: the living owner reads as started
    /// after its own file, and not after the one written since.
    #[test]
    fn a_living_owner_newer_than_its_own_file_alone_stops_nobody() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("sim.lock");
        std::fs::create_dir(&dir).unwrap();
        let me = std::process::id();
        std::fs::write(dir.join("owner"), format!("{me}\n")).unwrap();
        std::fs::write(dir.join("pid"), "27634\n").unwrap();
        let ago = |s| Utc::now() - TimeDelta::seconds(s);
        std::fs::File::options()
            .write(true)
            .open(dir.join("owner"))
            .unwrap()
            .set_modified(ago(3600).into())
            .unwrap();
        let t = procs(&[(27634, 1, 27634, "sh")]);
        let between = ago(1800);
        let started = |p: u32| if p == me { Some(between) } else { older(p) };
        assert!(lock_orphan_with(&dir, &t, &started, HOME).is_empty());
    }

    /// The reader of this system sets a real process before and after a file it wrote.
    #[cfg(unix)]
    #[test]
    fn the_start_this_system_tells_is_before_a_file_written_after_it() {
        let tmp = tempfile::tempdir().unwrap();
        let file = tmp.path().join("pid");
        let mut sleeper = std::process::Command::new("sleep")
            .arg("30")
            .spawn()
            .unwrap();
        std::thread::sleep(std::time::Duration::from_millis(100));
        std::fs::write(&file, "x").unwrap();
        let (started, written) = (started_beside_files(sleeper.id()), mtime(&file));
        let now = Utc::now();
        sleeper.kill().unwrap();
        sleeper.wait().unwrap();
        assert_eq!(
            claim_by_time(started, written, now),
            Claim::Ours,
            "started {started:?}, file written {written:?}, now {now:?}"
        );
    }

    #[test]
    fn a_dead_lock_owner_with_a_reparented_holder_is_an_orphan() {
        // 15 Nov: the shard (pid 27634, `sh scripts/e2e.sh`) held the sim lock while its
        // recorded owner (23363) was dead and init had adopted it.
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("sim.lock");
        std::fs::create_dir(&dir).unwrap();
        let me = std::process::id();
        let t = procs(&[
            (27634, 1, 27634, "sh"),
            (2, 400, 2, "sh"),
            (23363, 1, 23363, "sh"),
        ]);
        std::fs::write(dir.join("owner"), "999999999\n").unwrap();
        std::fs::write(dir.join("pid"), "27634\n").unwrap();
        assert_eq!(lock_orphan_with(&dir, &t, &older, HOME), vec![27634]);
        // A live owner holds the lock — nothing to prove.
        std::fs::write(dir.join("owner"), format!("{me}\n")).unwrap();
        assert!(
            lock_orphan_with(&dir, &t, &older, HOME).is_empty(),
            "owner alive"
        );
        // A dead holder is no orphan; a holder still under a live parent is not.
        std::fs::write(dir.join("owner"), "999999999\n").unwrap();
        std::fs::write(dir.join("pid"), "888888888\n").unwrap();
        assert!(
            lock_orphan_with(&dir, &t, &older, HOME).is_empty(),
            "holder gone too"
        );
        std::fs::write(dir.join("pid"), "2\n").unwrap();
        assert!(
            lock_orphan_with(&dir, &t, &older, HOME).is_empty(),
            "holder still parented"
        );
    }

    #[test]
    fn a_dead_lock_owner_orphans_its_whole_group() {
        // The e2e shard's owner died after a maestro failure. Left under a still-held lock:
        // the holder `sh` in its own group, the java driver and its WDA xcodebuild in the
        // dead owner's group — all orphans by definition, no matter their age or device.
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("sim.lock");
        std::fs::create_dir(&dir).unwrap();
        let t = procs(&[
            (48607, 1, 48607, "sh"),             // the recorded holder, its own group
            (65813, 1, 45872, "java"),           // a member of the dead owner's group
            (67397, 65813, 45872, "xcodebuild"), // a member's child, same group
            (70000, 999, 45872, "maestro"),      // a member still parented outside it
            (999, 1, 999, "zsh"),                // that live parent, a foreign group
        ]);
        std::fs::write(dir.join("owner"), "999999999\n").unwrap();
        std::fs::write(dir.join("pid"), "48607\n").unwrap();
        // No `pgid` file: nothing beyond the holder is proved.
        std::fs::write(dir.join("cwd"), "/w/tree\n").unwrap();
        let mut t = t;
        for (pid, at) in [
            (48607, "/w/tree"),
            (65813, "/w/tree/app"),
            (70000, "/w/tree"),
        ] {
            t.0.get_mut(&pid).unwrap().cwd = Some(at.into());
        }
        assert_eq!(lock_orphan_with(&dir, &t, &older, HOME), vec![48607]);
        std::fs::write(dir.join("pgid"), "45872\n").unwrap();
        // The group's leader is gone and the holder is in another: the driver goes by the
        // folder it runs in, and its child with it.
        assert_eq!(
            lock_orphan_with(&dir, &t, &older, HOME),
            vec![48607, 65813, 67397]
        );
        // A reused number of a group would not run there.
        t.0.get_mut(&65813).unwrap().cwd = Some("/w/tree-2".into());
        assert_eq!(lock_orphan_with(&dir, &t, &older, HOME), vec![48607]);
        t.0.get_mut(&65813).unwrap().cwd = None;
        assert_eq!(lock_orphan_with(&dir, &t, &older, HOME), vec![48607]);
        // A folder that tells too little apart takes nobody, and so does no `cwd` file.
        for broad in ["/", "/home", "/home/u", "/home/other", "w/tree"] {
            std::fs::write(dir.join("cwd"), format!("{broad}\n")).unwrap();
            t.0.get_mut(&65813).unwrap().cwd = Some(format!("{broad}/app"));
            assert_eq!(
                lock_orphan_with(&dir, &t, &older, HOME),
                vec![48607],
                "{broad}"
            );
        }
        std::fs::remove_file(dir.join("cwd")).unwrap();
        t.0.get_mut(&65813).unwrap().cwd = Some("/w/tree".into());
        assert_eq!(lock_orphan_with(&dir, &t, &older, HOME), vec![48607]);
    }

    /// With no work folder, the recorded group is followed only when it is proved the lock's.
    #[test]
    fn a_recorded_group_is_followed_when_the_holder_or_its_leader_proves_it() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("sim.lock");
        std::fs::create_dir(&dir).unwrap();
        std::fs::write(dir.join("owner"), "999999999\n").unwrap();
        std::fs::write(dir.join("pid"), "48607\n").unwrap();
        std::fs::write(dir.join("pgid"), "45872\n").unwrap();
        // Its leader lives and is the one the file names.
        let led = procs(&[
            (48607, 1, 48607, "sh"),
            (45872, 1, 45872, "sh"),
            (65813, 1, 45872, "java"),
            (67397, 65813, 45872, "xcodebuild"),
        ]);
        assert_eq!(
            lock_orphan_with(&dir, &led, &older, HOME),
            vec![45872, 48607, 65813, 67397]
        );
        let reused = |p: u32| if p == 45872 { newer(p) } else { older(p) };
        assert_eq!(lock_orphan_with(&dir, &led, &reused, HOME), vec![48607]);
        // The holder is in the recorded group itself.
        std::fs::write(dir.join("pgid"), "48607\n").unwrap();
        let held = procs(&[(48607, 1, 48607, "sh"), (65813, 1, 48607, "java")]);
        assert_eq!(
            lock_orphan_with(&dir, &held, &older, HOME),
            vec![48607, 65813]
        );
    }
}
