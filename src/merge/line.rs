//! The line of the merges that wait for one repository's gate lock on this machine, in the order
//! they were asked for (#2979). Beside the lock stands a folder with one file per waiter, named
//! by its [`Place`], so the order of the names is the order of the line. Only the first live one
//! tries the lock.
//!
//! A waiter lives while it holds an flock on its own file: the kernel ends that with a killed
//! process, and two waits inside one host stay two. The line only orders: the lock alone decides
//! who has the gate, so a merge of an older program, which knows no line, and a line that cannot
//! be read or written cost the order and nothing else.

use std::fs::File;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

use anyhow::{Result, bail};
use chrono::{DateTime, Utc};
use tokio::time::Instant;

use crate::lock::{Held, POLL, is_held, try_lock};

/// How long the lock stays free before the second in line may take it, a third twice that: the
/// first may be a stopped process, which lives and never tries.
const PASS_AFTER: Duration = Duration::from_secs(10);
/// How often one that is not the first looks whether the lock is free. Such a look can cost the
/// first one poll, so it is rarer than a poll.
const LOOK: Duration = Duration::from_secs(1);
/// What a file is called until its waiter holds it.
const NEW: &str = "new.";
/// A file still called that after this was left by a waiter that died in between.
const NEW_MAX: Duration = Duration::from_secs(60);

/// When a merge was asked for, and what orders two of the same moment.
#[derive(Debug, Clone, PartialEq)]
pub struct Place {
    at: DateTime<Utc>,
    tie: String,
}

impl Place {
    /// The place of a request made at `at`. A time in the future, as by another host's clock, is
    /// cut to now: made once per request, so its place does not move back each time it returns.
    pub(crate) fn asked(at: DateTime<Utc>, request: &str) -> Self {
        let tie = request.chars().filter(char::is_ascii_alphanumeric);
        Self {
            at: at.min(Utc::now()),
            tie: tie.collect(),
        }
    }

    /// The place of a merge that begins here, now.
    pub fn now() -> Self {
        Self::asked(Utc::now(), &ulid::Ulid::new().to_string())
    }

    pub(crate) fn at(&self) -> DateTime<Utc> {
        self.at
    }

    /// Its file's name. The last part keeps two hosts of one machine that run one request apart.
    fn name(&self) -> String {
        let ms = self.at.timestamp_millis().max(0);
        format!("{ms:015}.{}.{}", self.tie, ulid::Ulid::new())
    }
}

/// Whether `name` is a waiter's: `<15 digits>.<tie>.<id>`.
fn is_place(name: &str) -> bool {
    let mut parts = name.split('.');
    let ms = parts.next().unwrap_or_default();
    ms.len() == 15 && ms.bytes().all(|b| b.is_ascii_digit()) && parts.count() == 2
}

fn folder(lock: &Path) -> PathBuf {
    lock.with_extension("line")
}

/// One waiter's file, held. Every end of the wait drops it, and the file goes with it; one left
/// by a killed process is removed by the next that looks.
struct Ticket {
    dir: PathBuf,
    name: String,
    _held: Held,
}

impl Drop for Ticket {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(self.dir.join(&self.name));
    }
}

impl Ticket {
    /// Joins the line of `lock`. The file gets its name only once it is held, so nobody sees a
    /// live waiter's file free.
    fn join(lock: &Path, pr: u64, place: &Place) -> Result<Self> {
        let dir = folder(lock);
        if let Err(e) = std::fs::create_dir(&dir)
            && e.kind() != std::io::ErrorKind::AlreadyExists
        {
            return Err(e.into());
        }
        let new = format!("{NEW}{}", ulid::Ulid::new());
        let Some(held) = try_lock(&dir.join(&new))? else {
            bail!("a file of its own is held");
        };
        let mut ticket = Self {
            dir,
            name: new,
            _held: held,
        };
        ticket._held.note(&pr.to_string())?;
        let name = place.name();
        std::fs::rename(ticket.dir.join(&ticket.name), ticket.dir.join(&name))?;
        ticket.name = name;
        Ok(ticket)
    }

    /// The live ones before this one, the first first. Files whose waiter is gone are removed.
    fn ahead(&self) -> std::io::Result<Vec<PathBuf>> {
        let mut ahead = Vec::new();
        for entry in std::fs::read_dir(&self.dir)? {
            let entry = entry?;
            let name = entry.file_name();
            let Some(name) = name.to_str() else { continue };
            let new = name.starts_with(NEW);
            if !new && !(is_place(name) && *name < *self.name) {
                continue;
            }
            let path = entry.path();
            // A shared look: two that look at once do not take each other for the waiter.
            if is_held(&path) {
                if !new {
                    ahead.push(path);
                }
                continue;
            }
            // One that cannot be opened proves nothing: it holds nobody up, and stays.
            let old = |f: File| f.metadata().and_then(|m| m.modified()).ok()?.elapsed().ok();
            let gone = match File::open(&path) {
                Ok(_) if !new => true,
                Ok(f) => old(f).is_some_and(|age| age > NEW_MAX),
                Err(_) => false,
            };
            if gone {
                // lint-allow(proof): a file of this line's own, whose waiter no longer holds it.
                let _ = std::fs::remove_file(&path);
            }
        }
        ahead.sort();
        Ok(ahead)
    }
}

/// Since when a lock is seen free, looked at each [`LOOK`].
#[derive(Default)]
struct Free {
    since: Option<Instant>,
    looked: Option<Instant>,
}

impl Free {
    fn lasts(&mut self, lock: &Path) -> Duration {
        let now = Instant::now();
        if self.looked.is_none_or(|t| now - t >= LOOK) {
            self.looked = Some(now);
            self.since = match is_held(lock) {
                true => None,
                false => self.since.or(Some(now)),
            };
        }
        self.since.map_or(Duration::ZERO, |t| now - t)
    }
}

/// The gate lock `lock` for the merge of `pr`, in its turn; an error once `limit` is over.
/// While it waits, `stands` holds its place in the line, 1 the next, and 0 where there is no line.
pub(super) async fn take(
    lock: &Path,
    pr: u64,
    place: &Place,
    limit: Duration,
    say: &(dyn Fn(String) + Sync),
    stands: &AtomicU32,
) -> Result<Held> {
    let deadline = Instant::now() + limit;
    // Without a file in the line it polls, as every merge did before there was one.
    let mine = Ticket::join(lock, pr, place).ok();
    let mut free = Free::default();
    loop {
        let ahead = mine.as_ref().and_then(|t| t.ahead().ok());
        let placed = ahead.as_ref().map_or(0, |a| a.len() as u32 + 1);
        stands.store(placed, Ordering::Relaxed);
        let ahead = ahead.unwrap_or_default();
        let turn = ahead.is_empty() || free.lasts(lock) >= PASS_AFTER * ahead.len() as u32;
        if turn && let Some(held) = try_lock(lock)? {
            if !ahead.is_empty() {
                let who: Vec<String> = ahead.iter().map(|p| said(p)).collect();
                say(format!(
                    "#{pr}: the merge gate was free for {} s and not taken by {}: #{pr} goes first, they keep their place",
                    PASS_AFTER.as_secs() * ahead.len() as u64,
                    who.join(", ")
                ));
            }
            return Ok(held);
        }
        if Instant::now() >= deadline {
            bail!(
                "another merge gate still holds {} after {}s",
                lock.display(),
                limit.as_secs()
            );
        }
        tokio::time::sleep(POLL).await;
    }
}

/// Who waits with the file `path`, for a line of the log.
fn said(path: &Path) -> String {
    let pr = std::fs::read_to_string(path).unwrap_or_default();
    let at = path
        .file_name()
        .and_then(|n| n.to_str()?.split('.').next()?.parse().ok())
        .and_then(DateTime::from_timestamp_millis);
    let at = at.map_or("?".into(), |t| t.format("%H:%M:%S UTC").to_string());
    format!("#{} (asked {at})", pr.trim())
}

#[cfg(test)]
mod tests {
    use std::os::fd::{AsRawFd as _, BorrowedFd};
    use std::sync::Mutex;

    use rustix::fs::{FlockOperation, flock};

    use super::*;

    const HOUR: Duration = Duration::from_secs(3600);

    struct Rig {
        _dir: tempfile::TempDir,
        lock: PathBuf,
        /// The PRs that got the lock, in order.
        got: Mutex<Vec<u64>>,
        log: Mutex<Vec<String>>,
    }

    impl Rig {
        fn new() -> Self {
            let dir = tempfile::tempdir().unwrap();
            Self {
                lock: dir.path().join("gate.lock"),
                _dir: dir,
                got: Mutex::default(),
                log: Mutex::default(),
            }
        }

        async fn wait(&self, pr: u64, place: Place) -> Result<Held> {
            let say = |l| self.log.lock().unwrap().push(l);
            take(&self.lock, pr, &place, HOUR, &say, &AtomicU32::new(0)).await
        }

        /// Waits, notes its turn and lets go after two looks, as no gate is shorter.
        async fn merge(&self, pr: u64, place: Place) {
            let held = self.wait(pr, place).await.unwrap();
            self.got.lock().unwrap().push(pr);
            tokio::time::sleep(LOOK * 2).await;
            drop(held);
        }

        fn got(&self) -> Vec<u64> {
            self.got.lock().unwrap().clone()
        }

        /// One that stands in line and never tries, as a stopped process.
        fn stands(&self, pr: u64, place: &Place) -> Ticket {
            Ticket::join(&self.lock, pr, place).unwrap()
        }

        fn files(&self) -> usize {
            std::fs::read_dir(folder(&self.lock)).unwrap().count()
        }
    }

    /// Asked `ago` seconds ago.
    fn asked(ago: i64, id: &str) -> Place {
        Place::asked(Utc::now() - chrono::Duration::seconds(ago), id)
    }

    /// What a killed process leaves: the kernel closes its files, and nothing else runs.
    fn killed(t: Ticket) {
        let fd = t._held.as_raw_fd();
        std::mem::forget(t);
        // SAFETY: the forgotten ticket was the only owner of this descriptor.
        unsafe { libc::close(fd) };
    }

    #[tokio::test(start_paused = true)]
    async fn the_oldest_request_gets_the_gate_whoever_came_first() {
        let r = Rig::new();
        let gate = try_lock(&r.lock).unwrap().unwrap();
        // 8 is a local merge that begins now; 7 came over from another host before it began, and
        // joins after it.
        let later = async |secs, pr, place| {
            tokio::time::sleep(Duration::from_secs(secs)).await;
            r.merge(pr, place).await;
        };
        tokio::join!(
            later(0, 8, Place::now()),
            later(1, 6, asked(60, "b")),
            later(2, 7, asked(30, "c")),
            later(3, 5, asked(90, "a")),
            async {
                tokio::time::sleep(Duration::from_secs(30)).await;
                assert!(r.got().is_empty() && r.files() == 4);
                drop(gate);
            }
        );
        assert_eq!(r.got(), [5, 6, 7, 8]);
        assert_eq!(r.files(), 0, "nothing stays behind");
        assert!(r.log.lock().unwrap().is_empty(), "nobody was passed over");
    }

    #[test]
    fn equal_times_have_a_fixed_order_and_a_future_one_is_now() {
        let at = Utc::now() - chrono::Duration::seconds(5);
        let name = |id| Place::asked(at, id).name();
        assert!(name("a") < name("b"));
        assert_ne!(
            name("a"),
            name("a"),
            "one request on two hosts of a machine"
        );
        assert!(is_place(&name("a")) && is_place(&Place::asked(at, "x.y/z").name()));
        let early = Place::asked(DateTime::from_timestamp(-5, 0).unwrap(), "a");
        assert!(is_place(&early.name()));
        let ahead = Place::asked(Utc::now() + chrono::Duration::hours(1), "a");
        assert!(ahead.at() <= Utc::now());
        // Kept, it is the same place however late it joins again.
        assert_eq!(Place::asked(ahead.at(), "a"), ahead);
    }

    /// One wait of many inside one process ends, and the process lives on.
    #[tokio::test(start_paused = true)]
    async fn a_cancelled_or_failed_one_leaves_at_once() {
        let r = Rig::new();
        let gate = try_lock(&r.lock).unwrap().unwrap();
        let short = Duration::from_secs(5);
        let cancelled = tokio::time::timeout(short, r.wait(5, asked(90, "a")));
        let quiet = |_| {};
        let place = asked(60, "b");
        let stands = AtomicU32::new(0);
        let failed = take(&r.lock, 6, &place, short, &quiet, &stands);
        let (cancelled, failed, ()) = tokio::join!(cancelled, failed, async {
            tokio::time::sleep(Duration::from_secs(1)).await;
            assert_eq!(r.files(), 2);
        });
        assert!(cancelled.is_err());
        let why = failed.err().unwrap().to_string();
        assert!(why.starts_with("another merge gate still holds "), "{why}");
        assert_eq!(r.files(), 0);
        drop(gate);
        let before = Instant::now();
        r.merge(7, Place::now()).await;
        assert!(before.elapsed() < LOOK * 2 + POLL, "its turn at once");
    }

    /// A child started while a waiter stands must not keep its place once the waiter is dead.
    #[test]
    fn a_killed_one_goes_though_a_child_it_started_lives() {
        let r = Rig::new();
        let first = r.stands(5, &asked(90, "a"));
        let mut child = std::process::Command::new("sleep")
            .arg("600")
            .spawn()
            .unwrap();
        let second = r.stands(6, &asked(60, "b"));
        assert_eq!(second.ahead().unwrap().len(), 1);
        killed(first);
        // Another test's child has the file from its fork to its exec, so not the first look.
        let gone = (0..500).any(|_| {
            std::thread::sleep(Duration::from_millis(10));
            second.ahead().unwrap().is_empty()
        });
        let lives = child.try_wait().unwrap().is_none();
        let _ = child.kill();
        let _ = child.wait();
        assert!(lives && gone, "child lives: {lives}, place gone: {gone}");
        assert_eq!(r.files(), 1, "the dead one's file is removed");
    }

    #[test]
    fn a_look_takes_nobody_for_the_waiter() {
        let r = Rig::new();
        let first = r.stands(5, &asked(90, "a"));
        // What another test's child has from its fork to its exec: here over the first look.
        // SAFETY: the ticket has the descriptor open.
        let held = unsafe { BorrowedFd::borrow_raw(first._held.as_raw_fd()) };
        let mut copy = Some(held.try_clone_to_owned().unwrap());
        killed(first);
        let second = r.stands(6, &asked(60, "b"));
        let dead = std::fs::read_dir(folder(&r.lock))
            .unwrap()
            .map(|e| e.unwrap().path())
            .find(|p| !p.ends_with(&second.name))
            .unwrap();
        // Another one's look at the same moment.
        let look = File::open(&dead).unwrap();
        let gone = (0..500).any(|_| {
            std::thread::sleep(Duration::from_millis(10));
            let looks = flock(&look, FlockOperation::NonBlockingLockShared).is_ok();
            let gone = looks && second.ahead().unwrap().is_empty();
            drop(copy.take());
            gone
        });
        assert!(gone, "a look was taken for the waiter");
    }

    #[tokio::test(start_paused = true)]
    async fn a_look_at_the_lock_costs_the_first_one_poll() {
        let r = Rig::new();
        drop(try_lock(&r.lock).unwrap());
        let look = File::open(&r.lock).unwrap();
        flock(&look, FlockOperation::NonBlockingLockShared).unwrap();
        let before = Instant::now();
        let (held, ()) = tokio::join!(r.wait(5, Place::now()), async {
            tokio::task::yield_now().await;
            flock(&look, FlockOperation::Unlock).unwrap();
        });
        held.unwrap();
        assert!(before.elapsed() <= POLL + Duration::from_millis(5));
    }

    /// An older program polls the lock and stands in no line: it is waited for like any holder.
    #[tokio::test(start_paused = true)]
    async fn an_older_programs_merge_in_between_stops_nobody() {
        let r = Rig::new();
        let gate = try_lock(&r.lock).unwrap().unwrap();
        tokio::join!(
            r.merge(6, asked(60, "b")),
            r.merge(5, asked(90, "a")),
            async {
                tokio::time::sleep(Duration::from_secs(3)).await;
                drop(gate);
                let old = crate::lock::lock_within(&r.lock, HOUR, Duration::from_millis(1));
                let old = old.await.unwrap().unwrap();
                r.got.lock().unwrap().push(1);
                tokio::time::sleep(LOOK).await;
                drop(old);
            }
        );
        assert_eq!(r.got(), [1, 5, 6]);
    }

    #[tokio::test(start_paused = true)]
    async fn one_that_never_tries_is_passed_over_and_keeps_its_place() {
        let r = Rig::new();
        let stopped = r.stands(5, &asked(90, "a"));
        let before = Instant::now();
        tokio::join!(r.merge(7, asked(30, "c")), r.merge(6, asked(60, "b")));
        assert_eq!(r.got(), [6, 7], "in order behind it too");
        assert!(before.elapsed() >= PASS_AFTER * 2, "7 waited anew");
        let log = r.log.lock().unwrap().clone();
        assert_eq!(log.len(), 2, "{log:?}");
        assert!(log[0].starts_with("#6: ") && log[0].contains(" by #5 (asked "));
        assert_eq!(r.files(), 1);
        let next = r.stands(8, &Place::now());
        assert_eq!(next.ahead().unwrap().len(), 1, "5 is still the first");
        drop(stopped);
    }

    #[tokio::test(start_paused = true)]
    async fn a_line_that_cannot_be_used_is_no_line() {
        let r = Rig::new();
        // No folder can be made there.
        std::fs::write(folder(&r.lock), "").unwrap();
        tokio::join!(r.merge(6, asked(60, "b")), r.merge(5, asked(90, "a")));
        assert_eq!(r.got().len(), 2);
        std::fs::remove_file(folder(&r.lock)).unwrap();
        // The folder goes while one waits behind another.
        let first = r.stands(5, &asked(90, "a"));
        let before = Instant::now();
        tokio::join!(r.merge(6, asked(60, "b")), async {
            tokio::time::sleep(LOOK).await;
            std::fs::remove_dir_all(folder(&r.lock)).unwrap();
        });
        assert!(before.elapsed() < PASS_AFTER);
        drop(first);
        // Files that are nobody's place hold nobody.
        std::fs::create_dir(folder(&r.lock)).unwrap();
        for name in ["README", "1.a.b", "new.x", "000000000000001.a"] {
            std::fs::write(folder(&r.lock).join(name), "").unwrap();
        }
        let before = Instant::now();
        r.merge(7, Place::now()).await;
        assert!(before.elapsed() < LOOK * 2 + POLL);
        assert_eq!(r.files(), 4, "and are not this line's to remove yet");
    }
}
