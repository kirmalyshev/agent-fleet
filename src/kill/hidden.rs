//! #1589: `agent-fleet host` hides its environment and working directory (`hostseal::adopt`), so
//! `test_daemon` cannot read which data dir a throwaway one runs on. The kernel can: a host keeps
//! its replica open, SQLite holds a POSIX lock on an open database, and `/proc/locks` names the
//! holder's pid and the file, whatever the process hides. Nobody can write that for another
//! process, a child does not inherit it, and it ends with the process. Linux only: nothing hides
//! on macOS. Every doubt refuses.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use super::Proc;

/// The database a host keeps open in its data dir (`Paths::replica`).
const REPLICA: &str = "replica.db";
/// What a hub or host of a registered instance keeps open.
const DATABASES: [&str; 4] = [REPLICA, "replica.db-shm", "hub.db", "hub.db-shm"];
/// Longest the grounds are searched for the database.
const SEARCH: Duration = Duration::from_secs(10);

/// A file as the kernel names it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct File {
    major: u32,
    minor: u32,
    inode: u64,
}

/// One POSIX lock held. `pid` is 0 or -1 when the kernel cannot name the holder here.
#[derive(Debug, Clone, PartialEq, Eq)]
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
        && std::fs::read_to_string("/proc/locks")
            .ok()
            .and_then(|body| parse(&body))
            .is_some_and(|locks| holds_own_replica(pid, &locks, registered, grounds, others))
}

/// Whether `pid` is this user's and its environment is closed to this user.
#[cfg(target_os = "linux")]
pub fn hides(pid: u32) -> bool {
    use std::io::ErrorKind::PermissionDenied;
    // SAFETY: getuid has no preconditions.
    let uid = unsafe { libc::getuid() }.to_string();
    std::fs::read_to_string(format!("/proc/{pid}/status"))
        .is_ok_and(|s| crate::scan::uid_owned(&s, &uid))
        && std::fs::read(format!("/proc/{pid}/environ"))
            .is_err_and(|e| e.kind() == PermissionDenied)
}

#[cfg(not(target_os = "linux"))]
pub fn hides(_pid: u32) -> bool {
    false
}

/// Whether the locks show `pid` on a replica in one of `grounds` and on no registered
/// instance's database.
#[cfg(target_os = "linux")]
fn holds_own_replica(
    pid: u32,
    locks: &[Held],
    registered: &[(String, String)],
    grounds: &[String],
    others: &[String],
) -> bool {
    use std::io::ErrorKind::NotFound;
    let mine: Vec<File> = locks
        .iter()
        .filter(|l| l.pid == i64::from(pid))
        .map(|l| l.file)
        .collect();
    if mine.is_empty() {
        return false;
    }
    for (_, dir) in registered {
        for name in DATABASES {
            let file = match open(&Path::new(dir).join(name), true) {
                Ok((_, file, _)) => file,
                Err(e) if e.kind() == NotFound => continue,
                Err(_) => return false,
            };
            // By inode alone: some file systems show another device number in the lock table.
            if locks
                .iter()
                .any(|l| l.file.inode == file.inode && (l.pid == i64::from(pid) || l.pid <= 0))
            {
                return false;
            }
        }
    }
    let end = Instant::now() + SEARCH;
    grounds.iter().any(|ground| {
        replicas(Path::new(ground), &mine, end).iter().any(|path| {
            let Ok((fd, file, links)) = open(path, false) else {
                return false;
            };
            // Where the opened file is, not where the search saw it.
            let at = std::fs::read_link(format!("/proc/self/fd/{}", fd_number(&fd)));
            links == 1
                && mine.contains(&file)
                && !locks.iter().any(|l| l.file == file && l.pid <= 0)
                && at.is_ok_and(|at| at == *path)
                && !registered.iter().any(|(_, d)| path.starts_with(d))
                && !others
                    .iter()
                    .any(|o| path.starts_with(o) && Path::new(o).starts_with(ground))
        })
    })
}

#[cfg(not(target_os = "linux"))]
fn holds_own_replica(
    _: u32,
    _: &[Held],
    _: &[(String, String)],
    _: &[String],
    _: &[String],
) -> bool {
    let _ = (DATABASES, SEARCH);
    false
}

#[cfg(target_os = "linux")]
fn fd_number(fd: &std::os::fd::OwnedFd) -> i32 {
    std::os::fd::AsRawFd::as_raw_fd(fd)
}

/// The regular file at `path`: opened, what the kernel calls it, and its hard links, all of the
/// one opened file. `O_PATH`: closing a readable descriptor of a database would drop the locks
/// this process has on it.
#[cfg(target_os = "linux")]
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

/// The files under `ground` named as a replica with the inode of one in `held`; no link is
/// followed, what cannot be listed is passed over, and past `end` nothing more is found.
#[cfg(target_os = "linux")]
fn replicas(ground: &Path, held: &[File], end: Instant) -> Vec<PathBuf> {
    use std::os::unix::fs::DirEntryExt;
    let mut out = Vec::new();
    let mut dirs = vec![ground.to_path_buf()];
    while let Some(dir) = dirs.pop() {
        if Instant::now() > end {
            break;
        }
        for e in std::fs::read_dir(&dir).into_iter().flatten().flatten() {
            match e.file_type() {
                Ok(t) if t.is_dir() => dirs.push(e.path()),
                Ok(t)
                    if t.is_file()
                        && e.file_name() == REPLICA
                        && held.iter().any(|f| f.inode == e.ino()) =>
                {
                    out.push(e.path());
                }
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

    #[cfg(target_os = "linux")]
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
            println!("\nREADY");
            let _ = std::io::stdin().read_line(&mut String::new());
            drop(open);
        }

        /// Its stdout stays open, or its last lines fail.
        struct Host(
            Child,
            #[allow(dead_code)] BufReader<std::process::ChildStdout>,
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
                assert!(
                    out.by_ref()
                        .lines()
                        .map_while(Result::ok)
                        .any(|l| l == "READY")
                );
                Self(child, out)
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
            assert!(host.mine(&[&b.join("live")], &b.join("mine")));
        }

        #[test]
        fn another_agents_host_is_refused() {
            let (_tmp, b) = dirs();
            let host = Host::on(&[&b.join("other/data/replica.db")], false);
            assert!(!host.mine(&[], &b.join("mine")));
            // Its tree inside the caller's: the deeper record wins.
            let run = "agent-fleet host";
            assert!(!host.judged(run, &[], &b, &[&b.join("other")]));
            assert!(host.judged(run, &[], &b.join("other"), &[&b]), "around it");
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
                assert!(host.mine(&[], &b.join("mine")), "{name}: else accepted");
            }
        }

        #[test]
        fn a_registered_instance_that_cannot_be_read_refuses() {
            use std::os::unix::fs::PermissionsExt;
            let (_tmp, b) = dirs();
            let host = Host::on(&[&b.join("mine/data/replica.db")], false);
            let (live, mine) = (b.join("live"), b.join("mine"));
            assert!(host.mine(&[&live], &mine), "no database yet");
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
                let body = std::fs::read_to_string("/proc/locks").unwrap();
                parse(&body).unwrap().iter().any(|l| l.pid == pid)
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

        #[test]
        fn a_lock_line_that_does_not_name_the_file_or_holder_proves_nothing() {
            let (_tmp, b) = dirs();
            let db = b.join("mine/data/replica.db");
            std::fs::write(&db, "").unwrap();
            let (_, file, _) = open(&db, false).unwrap();
            let ground = [b.join("mine").to_str().unwrap().to_string()];
            let own = |locks: &[Held]| holds_own_replica(42, locks, &[], &ground, &[]);
            let held = |pid, file| Held { pid, file };
            assert!(own(&[held(42, file)]));
            assert!(!own(&[]), "no line");
            assert!(
                !own(&[held(0, file)]) && !own(&[held(-1, file)]),
                "no holder"
            );
            assert!(!own(&[held(42, file), held(-1, file)]), "one unnamed");
            let minor = file.minor + 1;
            assert!(!own(&[held(42, File { minor, ..file })]), "another device");
        }
    }
}
