//! The hub's and the host's own log file (#2272). The daemon points fd 1 and 2 at it, so every
//! line lands there, a panic's and a child's included, with no pipe that could hold the daemon
//! up. Two plain threads go with it: `log-copy` shows new lines on the old output and is the
//! only one a slow terminal can hold; `log-rotate` keeps the file at its limit. Neither is
//! joined, and neither ends the daemon.

use std::collections::BTreeMap;
use std::fs::File;
use std::io::{self, Write};
use std::os::fd::{AsRawFd, FromRawFd, RawFd};
use std::os::unix::fs::{DirBuilderExt, FileExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::time::{Duration, Instant, SystemTime};

/// Where the copy stood, from the image before an exec to the one after it: `pid:ino:offset`.
const COPIED: &str = "AGENT_FLEET_LOG_COPIED";

const STAMP: &str = "%Y-%m-%dT%H:%M:%SZ ";
const STAMP_LEN: usize = 21;
/// An endless line runs a part over its limit by what is written in this time.
const SIZE_LOOK: Duration = Duration::from_millis(100);
const GAP_LOOK: Duration = Duration::from_secs(1);
const COPY_LOOK: Duration = Duration::from_millis(100);
/// How long the daemon's end waits for the old output to have the last lines.
const AT_END: Duration = Duration::from_millis(500);

static ON: AtomicBool = AtomicBool::new(false);
static ACTIVE: OnceLock<Active> = OnceLock::new();
/// Writes of `eprintln!` that failed, and the OS error of the last one.
static LOST: AtomicU64 = AtomicU64::new(0);
static LOST_WHY: AtomicI32 = AtomicI32::new(0);

/// A line of `eprintln!` could not be written. Counted and nothing more: the caller is a thread
/// of the daemon, which nothing may hold up.
#[cfg_attr(test, allow(dead_code))] // A test build keeps std's `eprintln!`.
pub(crate) fn lost(e: &io::Error) {
    LOST_WHY.store(e.raw_os_error().unwrap_or(0), Ordering::Relaxed);
    LOST.fetch_add(1, Ordering::Relaxed);
}

struct Active {
    log: Arc<Log>,
    /// The fd 1 and 2 the daemon was started with.
    out: [RawFd; 2],
}

/// The time at the front of a line of `eprintln!`: nothing while there is no file.
#[cfg_attr(test, allow(dead_code))] // A test build keeps std's `eprintln!`.
pub(crate) struct Stamp;

impl std::fmt::Display for Stamp {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if !ON.load(Ordering::Relaxed) {
            return Ok(());
        }
        write!(f, "{}", chrono::Utc::now().format(STAMP))
    }
}

/// The file, its one old part and how far the copy is.
struct Log {
    path: PathBuf,
    old: PathBuf,
    max: u64,
    keep: Duration,
    parts: Mutex<Parts>,
    /// The part the copy reads (its number and inode) and how far.
    copied: Mutex<(u64, u64, u64)>,
}

#[derive(Default)]
struct Parts {
    /// The number of the part the daemon writes, the one at `path`.
    now: u64,
    /// The number of the part at `old`, when one of ours is there.
    old: Option<u64>,
    /// The size of each closed part, for what the old output missed.
    sizes: BTreeMap<u64, u64>,
}

fn locked<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Opens a part to write and read: ours, a plain file with one name, never through a link.
fn open_part(path: &Path) -> io::Result<File> {
    let f = File::options()
        .read(true)
        .append(true)
        .create(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    let m = f.metadata()?;
    // SAFETY: geteuid reads nothing of ours and cannot fail.
    let me = unsafe { libc::geteuid() };
    if !m.is_file() || m.uid() != me || m.nlink() != 1 {
        return Err(io::Error::other(
            "not a plain file of this user with one name",
        ));
    }
    f.set_permissions(std::fs::Permissions::from_mode(0o600))?;
    Ok(f)
}

/// Puts `file` on each of `fds`, one after the other.
fn point(fds: &[RawFd], file: RawFd) -> io::Result<()> {
    for &fd in fds {
        // SAFETY: dup2 on descriptors this process holds; it changes `fd` alone.
        if unsafe { libc::dup2(file, fd) } == -1 {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(())
}

/// A copy of `fd` that no child gets.
fn keep_fd(fd: RawFd) -> io::Result<File> {
    // SAFETY: F_DUPFD_CLOEXEC makes a new descriptor, which the `File` then owns.
    let new = unsafe { libc::fcntl(fd, libc::F_DUPFD_CLOEXEC, 3) };
    if new == -1 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `new` was just made and nothing else holds it.
    Ok(unsafe { File::from_raw_fd(new) })
}

/// When a part was begun: its first line's time, else now.
fn begun(file: &File) -> SystemTime {
    let mut head = [0u8; STAMP_LEN];
    file.read_exact_at(&mut head, 0)
        .ok()
        .and_then(|()| std::str::from_utf8(&head).ok())
        .and_then(|s| chrono::NaiveDateTime::parse_from_str(s, STAMP).ok())
        .map_or_else(SystemTime::now, |t| t.and_utc().into())
}

impl Log {
    fn new(path: PathBuf, max: u64, keep: Duration) -> Self {
        let mut old = path.clone().into_os_string();
        old.push(".1");
        Log {
            path,
            old: old.into(),
            max,
            keep,
            parts: Mutex::default(),
            copied: Mutex::default(),
        }
    }

    /// The daemon writes `new` from here on: the part it wrote is closed.
    fn close(parts: &mut Parts, file: &mut File, since: &mut SystemTime, new: File) {
        let closed = file.metadata().map_or(0, |m| m.len());
        let n = parts.now;
        parts.sizes.insert(n, closed);
        parts.now = n + 1;
        *file = new;
        *since = SystemTime::now();
    }

    /// Whether the name is still the file's: not removed, and not another's.
    fn named(&self, file: &File) -> bool {
        let id = |m: std::fs::Metadata| (m.dev(), m.ino());
        match (std::fs::symlink_metadata(&self.path), file.metadata()) {
            (Ok(there), Ok(ours)) => id(there) == id(ours),
            (Err(e), _) => e.kind() != io::ErrorKind::NotFound,
            _ => true,
        }
    }

    /// Renames a full or old part away, opens the new one, then moves `fds`: a line written in
    /// between lands in the old part. Without a new file the old one stays in use. A file that
    /// lost its name, to a person or a second daemon, is left and the name opened anew.
    fn rotate(&self, file: &mut File, since: &mut SystemTime, fds: &[RawFd]) {
        let age = |t: SystemTime| t.elapsed().unwrap_or_default();
        if std::fs::metadata(&self.old)
            .and_then(|m| m.modified())
            .is_ok_and(|t| age(t) > self.keep)
        {
            let _ = std::fs::remove_file(&self.old);
        }
        let open = || {
            let new = open_part(&self.path)?;
            point(fds, new.as_raw_fd())?;
            Ok::<_, io::Error>(new)
        };
        if !self.named(file) {
            if let Some(dir) = self.path.parent() {
                let _ = std::fs::DirBuilder::new().mode(0o700).create(dir);
            }
            let mut parts = locked(&self.parts);
            if let Ok(new) = open() {
                Self::close(&mut parts, file, since, new);
            }
            return;
        }
        let Ok(len) = file.metadata().map(|m| m.len()) else {
            return;
        };
        if len == 0 || (len < self.max && age(*since) < self.keep) {
            return;
        }
        // Held over the whole move: the copy opens parts by name under it.
        let mut parts = locked(&self.parts);
        if std::fs::rename(&self.path, &self.old).is_err() {
            return;
        }
        match open() {
            Ok(new) => {
                parts.old = Some(parts.now);
                Self::close(&mut parts, file, since, new);
            }
            Err(_) => {
                let _ = std::fs::rename(&self.old, &self.path);
            }
        }
    }

    fn rotate_for_ever(&self, mut file: File, fds: &[RawFd]) {
        let mut since = begun(&file);
        loop {
            self.rotate(&mut file, &mut since, fds);
            std::thread::sleep(SIZE_LOOK);
        }
    }

    /// Whether the old output has all the file holds.
    fn caught_up(&self) -> bool {
        let parts = locked(&self.parts);
        let (part, _, offset) = *locked(&self.copied);
        part == parts.now && std::fs::metadata(&self.path).is_ok_and(|m| offset == m.len())
    }
}

/// The time taken off the front of each line, for the old output, which had none. Lines come in
/// pieces of any length.
#[derive(Default)]
struct Strip {
    /// The start of a line not yet told from a time.
    held: Vec<u8>,
    inside: bool,
}

impl Strip {
    fn take(&mut self, bytes: &[u8], out: &mut Vec<u8>) {
        const SHAPE: &[u8; STAMP_LEN] = b"0000-00-00T00:00:00Z ";
        for &b in bytes {
            if self.inside {
                out.push(b);
                self.inside = b != b'\n';
                continue;
            }
            let want = SHAPE[self.held.len()];
            let fits = if want == b'0' {
                b.is_ascii_digit()
            } else {
                b == want
            };
            self.held.push(b);
            if !fits {
                out.append(&mut self.held);
                self.inside = b != b'\n';
            } else if self.held.len() == STAMP_LEN {
                self.held.clear();
                self.inside = true;
            }
        }
    }
}

/// A spell in which the file took no lines, told on the old output by the copy, which alone may
/// hang there. Its end goes to the file, so the gap is in it.
#[derive(Default)]
struct Gap {
    /// The losses already told as over.
    told: u64,
    /// The count at the last look.
    seen: u64,
    open: bool,
}

impl Gap {
    fn look(&mut self, lost: u64, why: i32, out: &mut impl Write, file: &mut impl Write) {
        if lost == self.told {
            return;
        }
        if !self.open {
            self.open = true;
            let why = io::Error::from_raw_os_error(why);
            let _ = writeln!(
                out,
                "agent-fleet: the log file cannot be written ({why}): lines are lost until there is room"
            );
        }
        // Lines come again: none lost since the last look, and the file takes this one.
        let line = format!(
            "{Stamp}agent-fleet: {} lines were lost while the log file could not be written\n",
            lost - self.told
        );
        if lost == self.seen && file.write_all(line.as_bytes()).is_ok() {
            self.told = lost;
            self.open = false;
        }
        self.seen = lost;
    }
}

/// The copy: where it reads, and the part after it once this one is closed.
struct Copy {
    log: Arc<Log>,
    file: File,
    part: u64,
    offset: u64,
    strip: Strip,
}

impl Copy {
    /// Copies the next piece to `out`; `false` when there is nothing new. A write that fails
    /// loses the piece for the old output alone.
    fn step(&mut self, out: &mut impl Write) -> bool {
        let mut buf = [0u8; 8192];
        // Read before the file is looked at: a part closed before this read is read to its end.
        let closed = locked(&self.log.parts).now > self.part;
        // Emptied under us, as by `: > hub.log`: from its start.
        if self.file.metadata().is_ok_and(|m| m.len() < self.offset) {
            self.offset = 0;
            self.strip = Strip::default();
            self.note();
        }
        let n = self.file.read_at(&mut buf, self.offset).unwrap_or(0);
        if n > 0 {
            let mut shown = Vec::with_capacity(n);
            self.strip.take(&buf[..n], &mut shown);
            let _ = out.write_all(&shown).and_then(|()| out.flush());
            self.offset += n as u64;
            self.note();
            return true;
        }
        closed && self.advance(out)
    }

    fn note(&self) {
        let ino = self.file.metadata().map_or(0, |m| m.ino());
        *locked(&self.log.copied) = (self.part, ino, self.offset);
    }

    /// On to the next part there is.
    fn advance(&mut self, out: &mut impl Write) -> bool {
        let (next, missed) = {
            let mut parts = locked(&self.log.parts);
            let (from, now) = (self.part + 1, parts.now);
            // The old part when it is one not read yet, else the one being written.
            let old = parts.old.filter(|o| (from..now).contains(o));
            let old = old.and_then(|o| Some((File::open(&self.log.old).ok()?, o)));
            let next = old.or_else(|| Some((File::open(&self.log.path).ok()?, now)));
            let Some((file, part)) = next else {
                return false;
            };
            let missed: u64 = parts.sizes.range(from..part).map(|p| p.1).sum();
            parts.sizes = parts.sizes.split_off(&part);
            ((file, part), missed)
        };
        let (file, part) = next;
        (self.file, self.part, self.offset) = (file, part, 0);
        self.note();
        if missed > 0 {
            self.strip = Strip::default();
            let _ = writeln!(
                out,
                "\nagent-fleet: the old output missed {missed} bytes of the log"
            );
        }
        true
    }

    fn copy_for_ever(mut self, mut out: File) {
        let mut gap = Gap::default();
        let mut looked = Instant::now();
        loop {
            if looked.elapsed() >= GAP_LOOK {
                looked = Instant::now();
                let (lost, why) = (&LOST, &LOST_WHY);
                gap.look(
                    lost.load(Ordering::Relaxed),
                    why.load(Ordering::Relaxed),
                    &mut out,
                    &mut io::stderr(),
                );
            }
            if !self.step(&mut out) {
                std::thread::sleep(COPY_LOOK);
            }
        }
    }
}

/// Where a new image's copy starts: where the one before the exec stood, else at the end.
fn resume(log: &Arc<Log>, file: &File, said: Option<&str>) -> io::Result<Copy> {
    let end = file.metadata()?.len();
    let stood = said.and_then(|s| {
        let mut n = s.split(':').map(|n| n.parse::<u64>().ok());
        let (pid, ino, offset) = (n.next()??, n.next()??, n.next()??);
        (pid == u64::from(std::process::id())).then_some((ino, offset))
    });
    let mut copy = Copy {
        log: log.clone(),
        file: File::open(&log.path)?,
        part: locked(&log.parts).now,
        offset: end,
        strip: Strip::default(),
    };
    if let Some((ino, offset)) = stood {
        if file.metadata()?.ino() == ino {
            copy.offset = offset;
        } else if let Ok(old) = File::open(&log.old)
            && old.metadata()?.ino() == ino
        {
            // It was still in the old part.
            let mut parts = locked(&log.parts);
            parts.now = parts.now.max(1);
            parts.old = Some(parts.now - 1);
            (copy.file, copy.part, copy.offset) = (old, parts.now - 1, offset);
        }
    }
    if copy.offset > copy.file.metadata()?.len() {
        copy.offset = 0;
    }
    copy.note();
    Ok(copy)
}

/// Points `fds` at `file` and runs `then`; when either fails, `back` is on them again, so no
/// daemon writes to a file that nothing limits.
fn switch(
    fds: [RawFd; 2],
    back: [RawFd; 2],
    file: RawFd,
    then: impl FnOnce() -> io::Result<()>,
) -> io::Result<()> {
    let done = point(&fds, file).and_then(|()| then());
    if done.is_err() {
        for (fd, was) in fds.into_iter().zip(back) {
            let _ = point(&[fd], was);
        }
    }
    done
}

/// Turns the file on for this daemon: `<dir>/log/<what>.log`, at most `max` bytes a part, one
/// old part, neither kept past `keep`.
pub(crate) fn start(what: &str, dir: &Path, max: u64, keep: Duration) -> io::Result<()> {
    let dir = dir.join("log");
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&dir)?;
    let log = Arc::new(Log::new(dir.join(format!("{what}.log")), max, keep));
    let file = open_part(&log.path)?;
    let said = std::env::var(COPIED).ok();
    let copy = resume(&log, &file, said.as_deref())?;
    let out = [keep_fd(1)?, keep_fd(2)?];
    let shown = out[1].try_clone()?;
    std::thread::Builder::new()
        .name("log-copy".into())
        .spawn(move || copy.copy_for_ever(shown))?;
    ON.store(true, Ordering::Relaxed);
    let (rotating, fd) = (log.clone(), file.as_raw_fd());
    let back = [out[0].as_raw_fd(), out[1].as_raw_fd()];
    switch([1, 2], back, fd, move || {
        std::thread::Builder::new()
            .name("log-rotate".into())
            .spawn(move || rotating.rotate_for_ever(file, &[1, 2]))
            .map(drop)
    })
    .inspect_err(|_| ON.store(false, Ordering::Relaxed))?;
    let out = out.map(std::os::fd::IntoRawFd::into_raw_fd);
    let _ = ACTIVE.set(Active { log, out });
    Ok(())
}

/// Waits, for a short time, until the old output has the last lines. A terminal that takes
/// nothing is not waited for longer.
pub(crate) fn flush() {
    let Some(a) = ACTIVE.get() else { return };
    let until = Instant::now() + AT_END;
    while !a.log.caught_up() && Instant::now() < until {
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// `flush` when dropped: a panic that ends the daemon is shown too.
pub(crate) struct AtEnd;

impl Drop for AtEnd {
    fn drop(&mut self) {
        flush();
    }
}

/// `std::process::exit` for a daemon.
pub(crate) fn exit(code: i32) -> ! {
    flush();
    std::process::exit(code)
}

/// The daemon ends on `e`: the line `main` would print, while there is still a copy to show it.
pub(crate) fn failed(e: &anyhow::Error) {
    if ACTIVE.get().is_some() {
        eprintln!("Error: {e:?}");
        exit(1);
    }
}

/// Makes `c`, which this process is about to exec, start on the outputs the daemon started on,
/// and copy on from where this one stands. Only for an exec of this process: the move of fd 1
/// and 2 happens here, so a program that follows without the file, an older one included, writes
/// where it did. `Command::exec` runs it in this same process: after an exec that failed, the
/// next line goes to the old output and not to the file.
pub(crate) fn hand_back(c: &mut std::process::Command) {
    use std::os::unix::process::CommandExt;
    let Some(a) = ACTIVE.get() else { return };
    flush();
    let (_, ino, offset) = *locked(&a.log.copied);
    c.env(COPIED, format!("{}:{ino}:{offset}", std::process::id()));
    let out = a.out;
    // SAFETY: dup2 alone, which is async-signal-safe.
    unsafe {
        c.pre_exec(move || {
            point(&[1], out[0])?;
            point(&[2], out[1])
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MONTH: Duration = Duration::from_secs(30 * 24 * 3600);

    /// A log in `dir` with its writer's handle, and an fd of the test's own in the place of the
    /// daemon's fd 1 and 2.
    fn log(dir: &Path, max: u64) -> (Arc<Log>, File, File, Copy) {
        let log = Arc::new(Log::new(dir.join("x.log"), max, MONTH));
        let file = open_part(&log.path).unwrap();
        let writer = file.try_clone().unwrap();
        let copy = resume(&log, &file, None).unwrap();
        (log, file, writer, copy)
    }

    fn drain(copy: &mut Copy) -> String {
        let mut out = Vec::new();
        while copy.step(&mut out) {}
        String::from_utf8(out).unwrap()
    }

    #[test]
    fn a_full_part_is_renamed_and_the_copy_shows_every_line_once() {
        let d = tempfile::tempdir().unwrap();
        let (log, mut file, mut fd, mut copy) = log(d.path(), 10);
        let mut since = SystemTime::now();
        writeln!(fd, "2026-01-02T03:04:05Z first line").unwrap();
        log.rotate(&mut file, &mut since, &[fd.as_raw_fd()]);
        writeln!(fd, "no time on this one").unwrap();
        assert_eq!(drain(&mut copy), "first line\nno time on this one\n");
        assert!(std::fs::read_to_string(&log.old).unwrap().contains("first"));
        assert_eq!(
            std::fs::read_to_string(&log.path).unwrap(),
            "no time on this one\n"
        );
        assert!(log.caught_up());
        let mode = std::fs::metadata(&log.path).unwrap().mode();
        assert_eq!(mode & 0o777, 0o600);
    }

    #[test]
    fn a_copy_held_over_two_rotations_says_what_it_missed() {
        let d = tempfile::tempdir().unwrap();
        let (log, mut file, mut fd, mut copy) = log(d.path(), 1);
        let mut since = SystemTime::now();
        for line in ["one", "two", "three", "four"] {
            writeln!(fd, "{line}").unwrap();
            log.rotate(&mut file, &mut since, &[fd.as_raw_fd()]);
        }
        // It held the first part open; `two` and `three` are gone, `four` is the old part.
        assert_eq!(
            drain(&mut copy),
            "one\n\nagent-fleet: the old output missed 10 bytes of the log\nfour\n"
        );
    }

    #[test]
    fn an_old_output_nobody_reads_does_not_stop_the_rotation() {
        let d = tempfile::tempdir().unwrap();
        let (log, file, mut fd, copy) = log(d.path(), 1 << 17);
        let (read, write) = io::pipe().unwrap();
        let copying = std::thread::spawn({
            let out = File::from(std::os::fd::OwnedFd::from(write));
            move || copy.copy_for_ever(out)
        });
        let fds = [fd.as_raw_fd()];
        let mut file = file;
        let mut since = SystemTime::now();
        // More than a pipe holds, so the copy stands in its write.
        for _ in 0..8 {
            fd.write_all(&[b'x'; 1 << 16]).unwrap();
            std::thread::sleep(Duration::from_millis(20));
            log.rotate(&mut file, &mut since, &fds);
        }
        assert!(locked(&log.parts).now >= 3);
        assert!(std::fs::metadata(&log.path).unwrap().len() < 1 << 18);
        assert!(!copying.is_finished() && !log.caught_up());
        drop(read);
    }

    #[test]
    fn a_spell_without_the_file_is_told_once_and_its_end_goes_to_the_file() {
        struct Full;
        impl Write for Full {
            fn write(&mut self, _: &[u8]) -> io::Result<usize> {
                Err(io::Error::from_raw_os_error(libc::ENOSPC))
            }
            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }
        let (mut gap, mut out, mut file) = (Gap::default(), Vec::new(), Vec::new());
        gap.look(0, 0, &mut out, &mut file);
        assert!(out.is_empty() && file.is_empty());
        for lost in [2, 3, 3] {
            gap.look(lost, libc::ENOSPC, &mut out, &mut Full);
        }
        gap.look(3, libc::ENOSPC, &mut out, &mut file);
        gap.look(3, libc::ENOSPC, &mut out, &mut file);
        let out = String::from_utf8(out).unwrap();
        assert_eq!(
            out.matches("cannot be written (No space").count(),
            1,
            "{out}"
        );
        assert_eq!(out.lines().count(), 1, "{out}");
        assert_eq!(
            String::from_utf8(file).unwrap(),
            "agent-fleet: 3 lines were lost while the log file could not be written\n"
        );
    }

    #[test]
    fn a_file_that_lost_its_name_is_left_and_the_name_opened_anew() {
        let d = tempfile::tempdir().unwrap();
        let (log, mut file, mut fd, mut copy) = log(d.path(), 1 << 20);
        let mut since = SystemTime::now();
        writeln!(fd, "before").unwrap();
        // `rm x.log`.
        std::fs::remove_file(&log.path).unwrap();
        log.rotate(&mut file, &mut since, &[fd.as_raw_fd()]);
        writeln!(fd, "after").unwrap();
        assert_eq!(drain(&mut copy), "before\nafter\n");
        assert!(!log.old.exists());
        // A second daemon renamed it away and began its own: that one's parts stay as they are.
        std::fs::rename(&log.path, &log.old).unwrap();
        std::fs::write(&log.path, "theirs\n").unwrap();
        log.rotate(&mut file, &mut since, &[fd.as_raw_fd()]);
        writeln!(fd, "ours").unwrap();
        assert_eq!(std::fs::read_to_string(&log.old).unwrap(), "after\n");
        assert_eq!(
            std::fs::read_to_string(&log.path).unwrap(),
            "theirs\nours\n"
        );
        assert_eq!(drain(&mut copy), "theirs\nours\n");
    }

    #[test]
    fn an_emptied_file_is_copied_from_its_start() {
        let d = tempfile::tempdir().unwrap();
        let (log, file, mut fd, mut copy) = log(d.path(), 1 << 20);
        writeln!(fd, "a long line before").unwrap();
        assert_eq!(drain(&mut copy), "a long line before\n");
        file.set_len(0).unwrap();
        assert!(!log.caught_up());
        writeln!(fd, "short").unwrap();
        assert_eq!(drain(&mut copy), "short\n");
        assert!(log.caught_up());
        // And by the image after an exec.
        let ino = file.metadata().unwrap().ino();
        let said = format!("{}:{ino}:500", std::process::id());
        let mut copy = resume(&log, &file, Some(&said)).unwrap();
        assert_eq!(drain(&mut copy), "short\n");
    }

    #[test]
    fn a_switch_that_fails_leaves_the_outputs_as_they_were() {
        let d = tempfile::tempdir().unwrap();
        let open = |name: &str| open_part(&d.path().join(name)).unwrap();
        let (mut one, mut two, new) = (open("one"), open("two"), open("new"));
        let kept = [one.try_clone().unwrap(), two.try_clone().unwrap()];
        let back = [kept[0].as_raw_fd(), kept[1].as_raw_fd()];
        let fds = [one.as_raw_fd(), two.as_raw_fd()];
        let no_thread = || Err(io::Error::other("no thread"));
        assert!(switch(fds, back, new.as_raw_fd(), no_thread).is_err());
        // The second move fails after the first was made.
        assert!(switch([fds[0], -1], back, new.as_raw_fd(), || Ok(())).is_err());
        write!(one, "1").unwrap();
        write!(two, "2").unwrap();
        let read = |name: &str| std::fs::read_to_string(d.path().join(name)).unwrap();
        assert_eq!([read("one"), read("two"), read("new")], ["1", "2", ""]);
    }

    #[test]
    fn a_link_or_a_second_name_is_not_written_to() {
        let d = tempfile::tempdir().unwrap();
        let theirs = d.path().join("theirs");
        std::fs::write(&theirs, "kept").unwrap();
        let link = d.path().join("link");
        std::os::unix::fs::symlink(&theirs, &link).unwrap();
        assert!(open_part(&link).is_err());
        let hard = d.path().join("hard");
        std::fs::hard_link(&theirs, &hard).unwrap();
        assert!(open_part(&hard).is_err());
        assert_eq!(std::fs::read_to_string(&theirs).unwrap(), "kept");
    }

    #[test]
    fn the_time_comes_off_lines_that_arrive_in_pieces() {
        let said = b"2026-01-02T03:04:05Z a\n2026 is a year\n\n2026-01-02T03:04:05Z b";
        for piece in [1, 3, 25, said.len()] {
            let (mut strip, mut out) = (Strip::default(), Vec::new());
            for p in said.chunks(piece) {
                strip.take(p, &mut out);
            }
            assert_eq!(out, b"a\n2026 is a year\n\nb", "{piece}");
        }
    }

    #[test]
    fn after_an_exec_the_copy_goes_on_where_it_stood() {
        let d = tempfile::tempdir().unwrap();
        let (log, mut file, mut fd, _) = log(d.path(), 1 << 20);
        writeln!(fd, "shown").unwrap();
        writeln!(fd, "not yet").unwrap();
        let ino = file.metadata().unwrap().ino();
        let said = format!("{}:{ino}:6", std::process::id());
        let mut copy = resume(&log, &file, Some(&said)).unwrap();
        assert_eq!(drain(&mut copy), "not yet\n");
        // The part was closed in between: its rest first, then the new one.
        log.rotate(
            &mut file,
            &mut (SystemTime::now() - 2 * MONTH),
            &[fd.as_raw_fd()],
        );
        writeln!(fd, "new part").unwrap();
        let mut copy = resume(&log, &file, Some(&said)).unwrap();
        assert_eq!(drain(&mut copy), "not yet\nnew part\n");
        // Another process's word is not this one's.
        let mut copy = resume(&log, &file, Some(&format!("1:{ino}:0"))).unwrap();
        assert_eq!(drain(&mut copy), "");
    }
}
