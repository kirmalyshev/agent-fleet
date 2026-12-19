//! A lock directory the host reports as a resource (`agent-fleet host --lock`): its holder and
//! waiters as seats, the diff between two reads, and the processes a dead owner left under it.

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::path::Path;

use chrono::{DateTime, Utc};

use super::{Procs, alive, line, mtime, started_of};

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

/// A lock directory, held while it exists. The holder's seat names the live pid of
/// `owner`, else of `pid` — a dead `owner` is no holder while the `pid` file's process
/// lives. `cwd` and `scope` files describe the holder. Waiters are files in
/// `<dir>.waiting/`, named `<unix seconds>.<pid>`, with the pid, scope and cwd on their
/// first three lines and, when written, the process start on the fourth. A waiter whose
/// process is gone, or is not the one that started then, does not count.
pub fn read_lock(dir: &Path) -> Lock {
    let file = |name: &str| dir.join(name);
    let pid_in = |name: &str| line(&file(name), 0).and_then(|l| l.parse::<u32>().ok());
    // A pid alone proves little once it can be reused: the holder counts only while the
    // same process holds it — a `running/<pid>` mark (the heavy queue's layout) records the
    // process start and pins it; a lock with no mark falls back to aliveness.
    let holds = |pid: u32| {
        alive(pid)
            && !matches!(
                (
                    line(&dir.join("running").join(pid.to_string()), 3)
                        .and_then(|s| s.parse::<i64>().ok()),
                    started_of(pid)
                ),
                (Some(was), Some(now)) if was != now.timestamp()
            )
    };
    let (owner, pid) = (pid_in("owner"), pid_in("pid"));
    let holder = if owner.is_some_and(holds) {
        let pid = owner.unwrap_or(0);
        Some(Seat::Holding {
            pid,
            started: started_of(pid),
            cwd: line(&file("cwd"), 0),
            scope: line(&file("scope"), 0),
            since: mtime(&file("owner")).unwrap_or_else(Utc::now),
        })
    } else if pid.is_some_and(holds) {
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

/// The pids orphaned under a held lock: the recorded `pid` holder alive under init while
/// `owner` names a dead process — nobody's pane could have started it — plus every member
/// of the lock's recorded `pgid` group whose ancestry reaches init or a proved pid, and
/// everything still parented into a proved pid. The tool list does not apply, and neither
/// does an age or device check: an owner that exits normally releases the lock first, so
/// a member of its group under a still-held lock is an orphan by definition. No `pgid`
/// file, or a member still parented by a live process outside the group, proves nothing
/// beyond the holder.
pub fn lock_orphan(dir: &Path, procs: &Procs) -> Vec<u32> {
    let pid_in = |name: &str| line(&dir.join(name), 0).and_then(|l| l.parse::<u32>().ok());
    let mut out = Vec::new();
    let Some(owner) = pid_in("owner") else {
        return out;
    };
    if alive(owner) {
        return out;
    }
    let Some(pid) = pid_in("pid") else {
        return out;
    };
    if procs.0.get(&pid).is_none_or(|p| p.ppid != 1) {
        return out;
    }
    let mut proved: HashSet<u32> = [pid].into_iter().collect();
    let group = pid_in("pgid");
    loop {
        let new: Vec<u32> = procs
            .0
            .iter()
            .filter(|(k, p)| {
                !proved.contains(*k)
                    && (proved.contains(&p.ppid)
                        || (p.ppid == 1 && group.is_some_and(|g| p.pgid == Some(g))))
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
/// recorded, is left alone. True when the directory is gone.
pub fn release_dead(dir: &Path) -> bool {
    let pid_in = |name: &str| line(&dir.join(name), 0).and_then(|l| l.parse::<u32>().ok());
    if pid_in("owner").is_none() || pid_in("pid").is_none() || read_lock(dir).holder.is_some() {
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
        assert_eq!(lock_orphan(&dir, &t), vec![27634]);
        // A live owner holds the lock — nothing to prove.
        std::fs::write(dir.join("owner"), format!("{me}\n")).unwrap();
        assert!(lock_orphan(&dir, &t).is_empty(), "owner alive");
        // A dead holder is no orphan; a holder still under a live parent is not.
        std::fs::write(dir.join("owner"), "999999999\n").unwrap();
        std::fs::write(dir.join("pid"), "888888888\n").unwrap();
        assert!(lock_orphan(&dir, &t).is_empty(), "holder gone too");
        std::fs::write(dir.join("pid"), "2\n").unwrap();
        assert!(lock_orphan(&dir, &t).is_empty(), "holder still parented");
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
        assert_eq!(lock_orphan(&dir, &t), vec![48607]);
        std::fs::write(dir.join("pgid"), "45872\n").unwrap();
        assert_eq!(lock_orphan(&dir, &t), vec![48607, 65813, 67397]);
    }
}
