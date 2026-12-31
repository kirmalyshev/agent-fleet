//! File locks between programs of this machine: an exclusive flock on a file. The kernel drops it
//! with its holder, so a killed holder leaves no lock behind. Nothing here removes the file, as a
//! waiter may have it open. What the file says is no part of the lock (a merge gate notes its PR
//! there). Uses no other module, so every module may use it.

use std::fs::{File, OpenOptions};
use std::os::fd::{AsRawFd, RawFd};
use std::path::Path;
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use rustix::fs::{FlockOperation, flock};

/// Holds an flock until dropped, then unlocks it outright. Closing the file is not enough: a
/// child that another thread forked meanwhile shares the open file and keeps the lock until it
/// execs, so the next flush would wrongly see a replay in progress.
pub(crate) struct Held(File);

/// The lock file in the data folder that the host and a coordinator's rotation hold over one look
/// at a pane and what they then type into it (#2714).
pub(crate) const TYPING: &str = "typing.flock";

impl Drop for Held {
    fn drop(&mut self) {
        let _ = flock(&self.0, FlockOperation::Unlock);
    }
}

impl Held {
    /// Puts `text` in the lock's file in place of what stood there, with no sync.
    pub(crate) fn note(&self, text: &str) -> std::io::Result<()> {
        self.0.set_len(0)?;
        std::os::unix::fs::FileExt::write_all_at(&self.0, text.as_bytes(), 0)
    }

    /// Says on the file, by its time of change, that the holder moved just now. No sync.
    pub(crate) fn touch(&self) -> std::io::Result<()> {
        self.0.set_modified(std::time::SystemTime::now())
    }
}

/// For a child that is to keep the lock held while it runs.
impl AsRawFd for Held {
    fn as_raw_fd(&self) -> RawFd {
        self.0.as_raw_fd()
    }
}

fn open(path: &Path) -> Result<File> {
    OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(path)
        .with_context(|| format!("open {}", path.display()))
}

/// The lock on `path` when it is free now, else `None`.
pub(crate) fn try_lock(path: &Path) -> Result<Option<Held>> {
    let f = open(path)?;
    match flock(&f, FlockOperation::NonBlockingLockExclusive) {
        Ok(()) => Ok(Some(Held(f))),
        Err(e) if e == rustix::io::Errno::WOULDBLOCK => Ok(None),
        Err(e) => Err(anyhow!("lock {}: {e}", path.display())),
    }
}

/// [`lock_blocking`] for a writer that may be kept from writing the folder, as a sandboxed
/// agent is: a lock on a read-only handle excludes the same. The file must then be there; what
/// the holder goes on to write still fails.
pub(crate) fn lock_blocking_read_only_too(path: &Path) -> Result<Held> {
    let f = open(path).or_else(|e| File::open(path).map_err(|_| e))?;
    flock(&f, FlockOperation::LockExclusive)
        .map_err(|e| anyhow!("lock {}: {e}", path.display()))?;
    Ok(Held(f))
}

/// The lock on `path`, however long its holder keeps it: this thread waits. For a holder that
/// only does local file work.
pub(crate) fn lock_blocking(path: &Path) -> Result<Held> {
    let f = open(path)?;
    flock(&f, FlockOperation::LockExclusive)
        .map_err(|e| anyhow!("lock {}: {e}", path.display()))?;
    Ok(Held(f))
}

/// The lock on `path`, asked for each `poll` until `limit` is over; then `None`.
pub(crate) async fn lock_within(
    path: &Path,
    limit: Duration,
    poll: Duration,
) -> Result<Option<Held>> {
    let deadline = tokio::time::Instant::now() + limit;
    loop {
        if let Some(held) = try_lock(path)? {
            return Ok(Some(held));
        }
        if tokio::time::Instant::now() >= deadline {
            return Ok(None);
        }
        tokio::time::sleep(poll).await;
    }
}

/// Whether somebody holds the lock on `path`. A shared probe, dropped at once: two that ask do not
/// see each other. A lock that cannot be opened is held by nobody.
pub(crate) fn is_held(path: &Path) -> bool {
    File::open(path).is_ok_and(|f| probe(&f))
}

/// The probe of [`is_held`]. It lets go outright, as [`Held`] does: a child forked meanwhile
/// would keep the lock shared until it execs, and whoever takes the lock next would be refused.
fn probe(f: &File) -> bool {
    match flock(f, FlockOperation::NonBlockingLockShared) {
        Ok(()) => {
            let _ = flock(f, FlockOperation::Unlock);
            false
        }
        Err(e) => e == rustix::io::Errno::WOULDBLOCK,
    }
}

/// How often a lock is asked for whose holder may keep it for long.
pub(crate) const POLL: Duration = Duration::from_millis(200);

/// `lock_within` for a caller that refuses when it is not free; `what` names the holder.
pub(crate) async fn lock_file(path: &Path, wait: Duration, what: &str) -> Result<Held> {
    match lock_within(path, wait, POLL).await? {
        Some(held) => Ok(held),
        None => bail!(
            "{what} still holds {} after {}s",
            path.display(),
            wait.as_secs()
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_lock_is_one_holders_until_it_is_dropped() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("x.lock");
        let first = try_lock(&path).unwrap().unwrap();
        assert!(try_lock(&path).unwrap().is_none());
        assert!(is_held(&path) && !is_held(&dir.path().join("none.lock")));
        let short = Duration::from_millis(20);
        assert!(lock_within(&path, short, short).await.unwrap().is_none());
        let why = lock_file(&path, Duration::ZERO, "a test")
            .await
            .err()
            .unwrap();
        assert!(why.to_string().starts_with("a test still holds "), "{why}");
        // One that waits gets it as soon as the holder lets go.
        let long = Duration::from_secs(20);
        let (next, ()) = tokio::join!(lock_within(&path, long, short), async {
            tokio::time::sleep(short).await;
            drop(first);
        });
        drop(next.unwrap().expect("free again"));
        drop(lock_blocking(&path).unwrap());
        assert!(!is_held(&path));
        assert!(
            try_lock(&dir.path().join("no/x.lock")).is_err(),
            "no such directory"
        );
    }

    /// A child that another thread forks shares the open file until it execs, and with it the
    /// lock; a second handle on that file stands for the child, so no timing is involved. The
    /// spool's replay lock is such a lock: a flush after one that ended must find it free.
    /// A loop of flushes beside a thread that starts programs no longer meets it (#1563): the
    /// spool's `sync_data` gives the child time to exec first. That hides the fault, it does not
    /// remove it, so [`Held`] still unlocks.
    #[test]
    fn a_dropped_lock_is_free_though_a_forked_child_still_has_the_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("x.lock");
        let held = try_lock(&path).unwrap().unwrap();
        let childs = held.0.try_clone().unwrap();
        drop(held);
        assert!(try_lock(&path).unwrap().is_some());
        drop(childs);
    }

    /// The same for a look: it met `merge::line`, where a look comes right before the try.
    #[test]
    fn a_look_leaves_the_lock_free_though_a_forked_child_still_has_the_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("x.lock");
        drop(try_lock(&path).unwrap().unwrap());
        let look = File::open(&path).unwrap();
        let childs = look.try_clone().unwrap();
        assert!(!probe(&look));
        drop(look);
        assert!(try_lock(&path).unwrap().is_some());
        drop(childs);
    }

    #[test]
    fn a_lock_file_that_cannot_be_written_still_excludes() {
        use std::os::unix::fs::PermissionsExt as _;
        let d = tempfile::tempdir().unwrap();
        let path = d.path().join("l");
        std::fs::write(&path, b"").unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o400)).unwrap();
        let held = lock_blocking_read_only_too(&path).unwrap();
        let other = File::open(&path).unwrap();
        assert!(flock(&other, FlockOperation::NonBlockingLockExclusive).is_err());
        drop(held);
        flock(&other, FlockOperation::NonBlockingLockExclusive).unwrap();
        assert!(lock_blocking_read_only_too(&d.path().join("none/l")).is_err());
    }
}
