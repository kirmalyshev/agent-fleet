//! #1589: `agent-fleet host` hides its environment and working directory (`hostseal::adopt`), so
//! `test_daemon` cannot read which data dir a throwaway one runs on. The kernel can: a host keeps
//! its replica open, SQLite holds a POSIX lock on an open database, and the kernel names the
//! holder's pid, whatever the process hides. Nobody can write that for another process, a child
//! does not inherit it, and it ends with the process. The kernel is asked twice over: about the
//! one file (`F_GETLK`, which loses nothing but names one holder of several) and for the whole
//! table (`/proc/locks`, which names them all but can lose a line, #1636). A replica is the
//! process's own by the first alone; a registered database refuses by either. The module is
//! Linux only: nothing hides on macOS. Every doubt refuses.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use super::Proc;

/// The database a host keeps open in its data dir (`Paths::replica`).
const REPLICA: &str = "replica.db";
/// What a hub or host of a registered instance keeps open.
const DATABASES: [&str; 4] = [REPLICA, "replica.db-shm", "hub.db", "hub.db-shm"];
/// Longest the grounds are searched for the database.
const SEARCH: Duration = Duration::from_secs(10);
/// Reads of the lock table a refusal rests on (#1636). The kernel hands the table out a page
/// at a time and resumes by position, so a lock taken or released between two pages moves the
/// lines after it past the reader: a held lock can be missing from one read, or be in it twice.
const READS: usize = 5;
/// Between two reads of the live table. A held lock was missing from four reads in a row in one
/// CI run, so reads back to back are not independent. Not proved to help: the run of misses has
/// not been made again.
const APART: Duration = Duration::from_millis(40);

/// A file as the kernel names it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct File {
    major: u32,
    minor: u32,
    inode: u64,
}

/// One POSIX lock held. `pid` is 0 or -1 when the kernel cannot name the holder here.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct Held {
    pid: i64,
    file: File,
}

/// The POSIX locks of a `/proc/locks` body; `None` when one of them does not read.
fn parse(body: &str) -> Option<Vec<Held>> {
    let mut out = Vec::new();
    for line in body.lines() {
        // `1: POSIX  ADVISORY  READ 4242 09:03:16673948 128 128`. A waiter has `->` before its
        // kind and holds nothing; SQLite takes no other kind.
        let words: Vec<&str> = line.split_whitespace().collect();
        if words.get(1) != Some(&"POSIX") {
            continue;
        }
        let mut at = words.get(5)?.split(':');
        let file = File {
            major: u32::from_str_radix(at.next()?, 16).ok()?,
            minor: u32::from_str_radix(at.next()?, 16).ok()?,
            inode: at.next()?.parse().ok()?,
        };
        out.push(Held {
            pid: words.get(4)?.parse().ok()?,
            file,
        });
    }
    Some(out)
}

/// Every line any of `READS` reads had: it only refuses, so one read is enough. `None` when one
/// read fails or has a line that does not read.
fn seen(mut read: impl FnMut() -> Option<String>) -> Option<HashSet<Held>> {
    let mut out = HashSet::new();
    for _ in 0..READS {
        out.extend(parse(&read()?)?);
    }
    Some(out)
}

/// A pid with a lock on the file opened as `at`, asked of the kernel about that file: one answer,
/// which no other lock can push out of view. `None` when no other process has one; an error when
/// it cannot be asked. 0 or -1 is a holder the kernel cannot name here. Only one of several
/// holders is named.
///
/// The file is opened to ask and closed again, and closing drops every POSIX lock this process
/// has on it: never to be called by a process that has the database open. `agent-fleet kill`,
/// the one caller, has none open when it judges.
fn holder(at: &std::os::fd::OwnedFd) -> std::io::Result<Option<i64>> {
    // Through the descriptor: the file that was looked at, whatever the path names now.
    let file = std::fs::File::open(opened(at))?;
    // SAFETY: a zeroed `flock` is a valid one: from the start, over the whole file.
    let mut lock: libc::flock = unsafe { std::mem::zeroed() };
    lock.l_type = libc::F_WRLCK as _;
    // SAFETY: the descriptor is open and `lock` lives over the call.
    let asked = unsafe {
        libc::fcntl(
            std::os::fd::AsRawFd::as_raw_fd(&file),
            libc::F_GETLK,
            &mut lock,
        )
    };
    if asked == -1 {
        return Err(std::io::Error::last_os_error());
    }
    Ok((lock.l_type != libc::F_UNLCK as libc::c_short).then_some(i64::from(lock.l_pid)))
}

/// Whether `p`, the process `pid`, is a scratch host of the caller's that hides its environment. `grounds` are the caller's own, resolved: its worktree, its fleet scratch and that
/// of the agents it leads. `others` are the trees recorded for other agents, resolved: one inside
/// a ground is not the caller's. `registered` is `Paths::instance_dirs`.
pub fn own_hidden_host(
    pid: u32,
    p: &Proc,
    registered: &[(String, String)],
    grounds: &[String],
    others: &[String],
) -> bool {
    let instance = |args: &str| super::flag_value(args, "--instance").map(str::to_string);
    let host = p.name == "agent-fleet"
        && p.args.as_deref().is_some_and(|args| {
            super::fleet_subcommand(args) == Some("host")
                && instance(args).is_none_or(|i| {
                    i == crate::client::DEFAULT_INSTANCE || registered.iter().all(|(n, _)| *n != i)
                })
        });
    host && hides(pid)
        && seen(table(pid)).is_some_and(|locks| {
            holds_own_replica(pid, &locks, holder, registered, grounds, others)
        })
}

/// The lock table, one read a call, each [`APART`] from the one before.
fn table(_pid: u32) -> impl FnMut() -> Option<String> {
    let mut again = false;
    move || {
        if std::mem::replace(&mut again, true) {
            std::thread::sleep(APART);
        }
        let body = std::fs::read_to_string("/proc/locks").ok();
        #[cfg(test)]
        why_read(_pid, body.as_deref());
        body
    }
}

/// #1636: what one read showed of `pid`, for a test that fails: the captured output is shown
/// then only. The logs are public: pids, inodes and counts, no path.
#[cfg(test)]
fn why_read(pid: u32, body: Option<&str>) {
    let Some(body) = body else {
        return eprintln!("why {pid}: the table did not read");
    };
    // `last` is the byte its last line starts at: where the kernel cut the table may matter.
    let (mut inodes, mut at, mut last) = (Vec::new(), 0, None);
    for line in body.split_inclusive('\n') {
        for h in parse(line).into_iter().flatten() {
            if h.pid == i64::from(pid) {
                inodes.push(h.file.inode);
                last = Some(at);
            }
        }
        at += line.len();
    }
    eprintln!(
        "why {pid}: a read of {} lines, {at} bytes has its locks on {inodes:?}, the last at byte {last:?}",
        body.lines().count()
    );
    for line in body.lines().filter(|l| parse(l).is_none()) {
        eprintln!("why {pid}: parse gives up on {line:?}");
    }
}

/// Whether `pid` is this user's and its environment is closed to this user.
pub fn hides(pid: u32) -> bool {
    use std::io::ErrorKind::PermissionDenied;
    // SAFETY: getuid has no preconditions.
    let uid = unsafe { libc::getuid() }.to_string();
    std::fs::read_to_string(format!("/proc/{pid}/status"))
        .is_ok_and(|s| crate::scan::uid_owned(&s, &uid))
        && std::fs::read(format!("/proc/{pid}/environ"))
            .is_err_and(|e| e.kind() == PermissionDenied)
}

/// Whether `pid` holds a replica in one of `grounds`, as `ask` says of that file, and no
/// registered instance's database, as neither `ask` nor the `table` says.
fn holds_own_replica(
    pid: u32,
    table: &HashSet<Held>,
    ask: impl Fn(&std::os::fd::OwnedFd) -> std::io::Result<Option<i64>>,
    registered: &[(String, String)],
    grounds: &[String],
    others: &[String],
) -> bool {
    use std::io::ErrorKind::NotFound;
    let pid = i64::from(pid);
    for (_, dir) in registered {
        for name in DATABASES {
            let (fd, file, _) = match open(&Path::new(dir).join(name), true) {
                Ok(opened) => opened,
                Err(e) if e.kind() == NotFound => continue,
                Err(_) => return false,
            };
            // By inode alone: some file systems show another device number in the lock table.
            #[cfg(test)]
            eprintln!("why {pid}: a registered database has inode {}", file.inode);
            // Another one's lock is no word on `pid`: the table may name it as a second holder.
            match ask(&fd) {
                Ok(Some(held)) if held == pid || held <= 0 => return false,
                Ok(_) => {}
                Err(_) => return false,
            }
            if table
                .iter()
                .any(|l| l.file.inode == file.inode && (l.pid == pid || l.pid <= 0))
            {
                return false;
            }
        }
    }
    let end = Instant::now() + SEARCH;
    grounds.iter().any(|ground| {
        replicas(Path::new(ground), end).iter().any(|path| {
            let Ok((fd, file, links)) = open(path, false) else {
                return false;
            };
            // Where the opened file is, not where the search saw it.
            let at = std::fs::read_link(opened(&fd));
            let held = ask(&fd).ok().flatten() == Some(pid);
            let unnamed = table.iter().any(|l| l.file == file && l.pid <= 0);
            #[cfg(test)]
            eprintln!(
                "why {pid}: replica inode {}: links {links}, held {held}, unnamed holder {unnamed}, \
                 still there {}, registered {}, another's {}",
                file.inode,
                at.as_ref().is_ok_and(|at| at == path),
                registered.iter().any(|(_, d)| path.starts_with(d)),
                others
                    .iter()
                    .any(|o| path.starts_with(o) && Path::new(o).starts_with(ground))
            );
            links == 1
                && held
                && !unnamed
                && at.is_ok_and(|at| at == *path)
                && !registered.iter().any(|(_, d)| path.starts_with(d))
                && !others
                    .iter()
                    .any(|o| path.starts_with(o) && Path::new(o).starts_with(ground))
        })
    })
}

/// The name of `fd` in this process: opening it opens the same file, reading it says where.
fn opened(fd: &std::os::fd::OwnedFd) -> PathBuf {
    format!("/proc/self/fd/{}", std::os::fd::AsRawFd::as_raw_fd(fd)).into()
}

/// The regular file at `path`: opened, what the kernel calls it, and its hard links, all of the
/// one opened file. `O_PATH`: closing a readable descriptor of a database would drop the locks
/// this process has on it.
fn open(path: &Path, follow: bool) -> std::io::Result<(std::os::fd::OwnedFd, File, u64)> {
    use rustix::fs::{FileType, Mode, OFlags};
    let mut flags = OFlags::PATH | OFlags::CLOEXEC;
    if !follow {
        flags |= OFlags::NOFOLLOW;
    }
    let fd = rustix::fs::open(path, flags, Mode::empty())?;
    let s = rustix::fs::fstat(&fd)?;
    if FileType::from_raw_mode(s.st_mode) != FileType::RegularFile {
        return Err(std::io::Error::other("no regular file"));
    }
    let file = File {
        major: rustix::fs::major(s.st_dev),
        minor: rustix::fs::minor(s.st_dev),
        inode: s.st_ino,
    };
    Ok((fd, file, s.st_nlink as u64))
}

/// The files under `ground` named as a replica; no link is
/// followed, what cannot be listed is passed over, and past `end` nothing more is found.
fn replicas(ground: &Path, end: Instant) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut dirs = vec![ground.to_path_buf()];
    while let Some(dir) = dirs.pop() {
        if Instant::now() > end {
            break;
        }
        for e in std::fs::read_dir(&dir).into_iter().flatten().flatten() {
            match e.file_type() {
                Ok(t) if t.is_dir() => dirs.push(e.path()),
                Ok(t) if t.is_file() && e.file_name() == REPLICA => out.push(e.path()),
                _ => {}
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_lock_line_reads_whole_or_the_table_proves_nothing() {
        let line = "1: POSIX  ADVISORY  READ 4242 09:03:16673948 128 128\n";
        let held = |pid| Held {
            pid,
            file: File {
                major: 9,
                minor: 3,
                inode: 16_673_948,
            },
        };
        assert_eq!(parse(line), Some(vec![held(4242)]));
        assert_eq!(parse(&line.replace("4242", "-1")), Some(vec![held(-1)]));
        let others = "2: FLOCK  ADVISORY  WRITE 7 00:1b:5 0 EOF\n\
                      1: -> POSIX  ADVISORY  WRITE 4242 09:03:5 0 EOF\n";
        assert_eq!(parse(others), Some(vec![]), "another kind, and a waiter");
        for bad in [
            line.replace("4242", "?"),
            line.replace("09:03:16673948", "<none>:0"),
            line.replace("09:03:16673948", "16673948"),
            "1: POSIX ADVISORY READ\n".into(),
        ] {
            assert_eq!(parse(&bad), None, "{bad}");
        }
    }

    mod held {
        use super::super::*;
        use std::io::{BufRead, BufReader, Read};
        use std::process::{Child, Command, Stdio};

        const STAND_IN: &str = "kill::hidden::tests::held::a_host_stand_in";
        const DBS: &str = "AGENT_FLEET_TEST_HIDDEN_DBS";
        const SHOWS: &str = "AGENT_FLEET_TEST_HIDDEN_SHOWS";

        /// Not a test of its own: the process the others look at. Holds the databases it is told
        /// to open and hides, as a host does, until its stdin closes.
        #[test]
        fn a_host_stand_in() {
            let Ok(dbs) = std::env::var(DBS) else { return };
            let open: Vec<_> = std::env::split_paths(&dbs)
                .map(|p| crate::store::Store::open(&p).unwrap())
                .collect();
            if std::env::var_os(SHOWS).is_none() {
                crate::hostseal::adopt();
            }
            let pid = std::process::id().to_string();
            let table = std::fs::read_to_string("/proc/locks").unwrap_or_default();
            let own = table
                .lines()
                .filter(|l| l.split_whitespace().nth(4) == Some(pid.as_str()))
                .count();
            println!("\nlocks at ready: {own}\nREADY");
            let _ = std::io::stdin().read_line(&mut String::new());
            drop(open);
        }

        /// Its stdout stays open, or its last lines fail.
        struct Host(
            Child,
            #[allow(dead_code)] BufReader<std::process::ChildStdout>,
            /// What it printed up to `READY`.
            Vec<String>,
        );

        impl Host {
            fn on(dbs: &[&Path], shows: bool) -> Self {
                let mut c = Command::new(std::env::current_exe().unwrap());
                c.args([STAND_IN, "--exact", "--nocapture"])
                    .env(DBS, std::env::join_paths(dbs).unwrap())
                    .stdin(Stdio::piped())
                    .stdout(Stdio::piped());
                if shows {
                    c.env(SHOWS, "1");
                }
                let mut child = c.spawn().unwrap();
                let mut out = BufReader::new(child.stdout.take().unwrap());
                let mut said = Vec::new();
                for line in out.by_ref().lines().map_while(Result::ok) {
                    said.push(line);
                    if said.last().is_some_and(|l| l == "READY") {
                        break;
                    }
                }
                assert!(said.last().is_some_and(|l| l == "READY"));
                Self(child, out, said)
            }

            /// #1636: for a refusal that should not be: is it there, what did it say, does it
            /// hold its lock now and a moment later.
            fn why(&self) -> String {
                let pid = self.0.id();
                let state = std::fs::read_to_string(format!("/proc/{pid}/status"))
                    .ok()
                    .and_then(|s| {
                        s.lines()
                            .find_map(|l| l.strip_prefix("State:"))
                            .map(|l| l.trim().to_string())
                    });
                eprintln!("why {pid}: now, then 100 ms later");
                why_read(pid, table(pid)().as_deref());
                std::thread::sleep(Duration::from_millis(100));
                why_read(pid, table(pid)().as_deref());
                format!("child {pid} {state:?}, said {:?}", self.2)
            }

            fn judged(
                &self,
                args: &str,
                registered: &[&Path],
                mine: &Path,
                others: &[&Path],
            ) -> bool {
                let text = |p: &Path| p.to_str().unwrap().to_string();
                let reg: Vec<_> = registered
                    .iter()
                    .enumerate()
                    .map(|(i, d)| (format!("live{i}"), text(d)))
                    .collect();
                let others: Vec<_> = others.iter().map(|o| text(o)).collect();
                let p = Proc {
                    ppid: 1,
                    name: args.split(' ').next().unwrap().into(),
                    args: Some(args.into()),
                    service: None,
                };
                own_hidden_host(self.0.id(), &p, &reg, &[text(mine)], &others)
            }

            fn mine(&self, registered: &[&Path], ground: &Path) -> bool {
                self.judged("agent-fleet host", registered, ground, &[])
            }
        }

        impl Drop for Host {
            fn drop(&mut self) {
                drop(self.0.stdin.take());
                let _ = self.0.wait();
            }
        }

        /// A resolved base with the dirs `mine/data`, `other/data` and `live`.
        fn dirs() -> (tempfile::TempDir, PathBuf) {
            let tmp = tempfile::tempdir().unwrap();
            let base = tmp.path().canonicalize().unwrap();
            for d in ["mine/data", "other/data", "live"] {
                std::fs::create_dir_all(base.join(d)).unwrap();
            }
            (tmp, base)
        }

        /// Fails when a new SQLite stops holding the lock: `kill` then refuses every such host.
        #[test]
        fn a_hidden_host_on_a_replica_in_the_callers_ground_is_its_own() {
            let (_tmp, b) = dirs();
            let host = Host::on(&[&b.join("mine/data/replica.db")], false);
            assert!(hides(host.0.id()));
            assert!(
                host.mine(&[&b.join("live")], &b.join("mine")),
                "{}",
                host.why()
            );
        }

        #[test]
        fn another_agents_host_is_refused() {
            let (_tmp, b) = dirs();
            let host = Host::on(&[&b.join("other/data/replica.db")], false);
            assert!(!host.mine(&[], &b.join("mine")));
            // Its tree inside the caller's: the deeper record wins.
            let run = "agent-fleet host";
            assert!(!host.judged(run, &[], &b, &[&b.join("other")]));
            assert!(
                host.judged(run, &[], &b.join("other"), &[&b]),
                "around it: {}",
                host.why()
            );
        }

        #[test]
        fn a_live_host_is_refused_also_through_a_link() {
            let (_tmp, b) = dirs();
            let db = b.join("live/replica.db");
            let host = Host::on(&[&db], false);
            let (live, mine) = (b.join("live"), b.join("mine"));
            assert!(!host.mine(&[&live], &mine));
            assert!(!host.mine(&[&live], &live), "its dir is no ground");
            std::os::unix::fs::symlink(&live, mine.join("linked")).unwrap();
            std::os::unix::fs::symlink(&db, mine.join("replica.db")).unwrap();
            assert!(!host.mine(&[], &mine), "symlinks");
            std::fs::remove_file(mine.join("replica.db")).unwrap();
            std::fs::hard_link(&db, mine.join("replica.db")).unwrap();
            assert!(!host.mine(&[&live], &mine), "a hard link");
            assert!(!host.mine(&[], &mine), "by its link count alone");
        }

        #[test]
        fn one_that_also_holds_a_registered_database_is_refused() {
            let (_tmp, b) = dirs();
            for name in ["replica.db", "hub.db"] {
                let live = b.join("live").join(name);
                let host = Host::on(&[&b.join("mine/data/replica.db"), &live], false);
                assert!(!host.mine(&[&b.join("live")], &b.join("mine")), "{name}");
                assert!(
                    host.mine(&[], &b.join("mine")),
                    "{name}: else accepted: {}",
                    host.why()
                );
            }
        }

        #[test]
        fn a_registered_instance_that_cannot_be_read_refuses() {
            use std::os::unix::fs::PermissionsExt;
            let (_tmp, b) = dirs();
            let host = Host::on(&[&b.join("mine/data/replica.db")], false);
            let (live, mine) = (b.join("live"), b.join("mine"));
            assert!(
                host.mine(&[&live], &mine),
                "no database yet: {}",
                host.why()
            );
            std::fs::create_dir(live.join("hub.db")).unwrap();
            assert!(!host.mine(&[&live], &mine), "no file");
            std::fs::remove_dir(live.join("hub.db")).unwrap();
            let mode = |m| std::fs::set_permissions(&live, std::fs::Permissions::from_mode(m));
            mode(0o000).unwrap();
            // Root reads it all the same.
            let closed = std::fs::read_dir(&live).is_err();
            let accepted = host.mine(&[&live], &mine);
            mode(0o755).unwrap();
            assert!(!(closed && accepted), "a closed dir");
        }

        #[test]
        fn the_lock_ends_with_its_holder() {
            let (_tmp, b) = dirs();
            let host = Host::on(&[&b.join("mine/data/replica.db")], false);
            let pid = i64::from(host.0.id());
            let holds = || {
                let read = || std::fs::read_to_string("/proc/locks").ok();
                seen(read).unwrap().iter().any(|l| l.pid == pid)
            };
            assert!(holds());
            drop(host);
            assert!(!holds(), "a reused pid starts with none");
        }

        #[test]
        fn only_a_host_that_hides_is_judged_by_its_database() {
            let (_tmp, b) = dirs();
            let db = b.join("mine/data/replica.db");
            let host = Host::on(&[&db], false);
            for args in [
                "agent-fleet status",
                "agent-fleet",
                "python3 host",
                "agent-fleet --instance live0 host",
            ] {
                assert!(
                    !host.judged(args, &[&b.join("live")], &b.join("mine"), &[]),
                    "{args}"
                );
            }
            drop(host);
            let open = Host::on(&[&db], true);
            assert!(!hides(open.0.id()));
            assert!(!open.mine(&[], &b.join("mine")), "its environment decides");
        }

        /// The reads one judgement makes, as `/proc/locks` bodies: each a list of lines.
        fn reads(bodies: [&[&str]; READS]) -> Option<HashSet<Held>> {
            let mut next = bodies.iter().map(|lines| lines.concat());
            seen(|| next.next())
        }

        fn line(pid: i64, file: File) -> String {
            let File {
                major,
                minor,
                inode,
            } = file;
            format!("1: POSIX  ADVISORY  READ {pid} {major:02x}:{minor:02x}:{inode} 128 128\n")
        }

        /// A replica in the caller's ground and a registered database: the judgement of pid 42
        /// by what the table's reads had and what the kernel says of each of the two files.
        struct Two {
            _tmp: tempfile::TempDir,
            mine: File,
            live: File,
            ground: [String; 1],
            registered: [(String, String); 1],
        }

        impl Two {
            fn new() -> Self {
                let (tmp, b) = dirs();
                let (mine, live) = (b.join("mine/data/replica.db"), b.join("live/hub.db"));
                std::fs::write(&mine, "").unwrap();
                std::fs::write(&live, "").unwrap();
                let text = |p: PathBuf| p.to_str().unwrap().to_string();
                Self {
                    mine: open(&mine, false).unwrap().1,
                    live: open(&live, false).unwrap().1,
                    ground: [text(b.join("mine"))],
                    registered: [("live".to_string(), text(b.join("live")))],
                    _tmp: tmp,
                }
            }

            /// `mine` and `live`: the holder the kernel names of each, `Err` when it cannot say.
            fn judged(
                &self,
                table: Option<HashSet<Held>>,
                mine: Result<Option<i64>, ()>,
                live: Result<Option<i64>, ()>,
            ) -> bool {
                let ask = |at: &std::os::fd::OwnedFd| {
                    let inode = rustix::fs::fstat(at)?.st_ino;
                    let said = if inode == self.mine.inode { mine } else { live };
                    said.map_err(|()| std::io::Error::other("cannot say"))
                };
                table.is_some_and(|t| {
                    holds_own_replica(42, &t, ask, &self.registered, &self.ground, &[])
                })
            }
        }

        #[test]
        fn a_replica_is_its_own_by_what_the_kernel_says_of_the_file() {
            let two = Two::new();
            let none = || Some(HashSet::new());
            assert!(
                two.judged(none(), Ok(Some(42)), Ok(None)),
                "no line in the table"
            );
            assert!(
                two.judged(none(), Ok(Some(42)), Ok(Some(7))),
                "another's live"
            );
            for not in [Ok(None), Ok(Some(7)), Ok(Some(0)), Ok(Some(-1)), Err(())] {
                assert!(!two.judged(none(), not, Ok(None)), "{not:?}");
            }
            let held = line(42, two.mine);
            let table = reads([&[&held]; READS]);
            assert!(!two.judged(table, Ok(None), Ok(None)), "the table alone");
        }

        #[test]
        fn a_registered_database_refuses_by_the_kernel_or_by_any_one_read() {
            let two = Two::new();
            let none = || Some(HashSet::new());
            for held in [Ok(Some(42)), Ok(Some(0)), Ok(Some(-1)), Err(())] {
                assert!(!two.judged(none(), Ok(Some(42)), held), "{held:?}");
            }
            // A second holder the kernel does not name, in one read of five.
            let (second, unnamed) = (line(42, two.live), line(-1, two.live));
            for one in [second, unnamed] {
                let table = reads([&[], &[], &[&one], &[], &[]]);
                assert!(!two.judged(table, Ok(Some(42)), Ok(Some(7))), "{one}");
            }
            let unnamed = line(-1, two.mine);
            let table = reads([&[], &[], &[], &[&unnamed], &[]]);
            assert!(
                !two.judged(table, Ok(Some(42)), Ok(None)),
                "an unnamed holder"
            );
            let bad = reads([&[], &[], &[], &[], &["1: POSIX\n"]]);
            assert!(!two.judged(bad, Ok(Some(42)), Ok(None)));
        }

        #[test]
        fn the_kernel_names_the_holder_of_a_file_and_no_one_after_it() {
            let (_tmp, b) = dirs();
            let db = b.join("mine/data/replica.db");
            let host = Host::on(&[&db], false);
            let ask = || holder(&open(&db, false).unwrap().0).unwrap();
            assert_eq!(ask(), Some(i64::from(host.0.id())));
            drop(host);
            assert_eq!(ask(), None);
        }
    }
}
