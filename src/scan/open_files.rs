//! What a process has open or stands in, as proof a directory is still in use: the open-file
//! probe (`lsof`, or `/proc` on Linux), the wait for a tree to come free, and each process's cwd.

use std::collections::{BTreeMap, HashMap};
use std::path::Path;

#[cfg(target_os = "linux")]
use super::inside;
use super::{BLOCK_MAX, Deleted, Procs};

/// `lsof` by absolute path: a supervisor's PATH (launchd's default) lacks `/usr/sbin`, where
/// macOS keeps it.
pub fn lsof_path() -> &'static str {
    pick_lsof(|p| Path::new(p).exists())
}

fn pick_lsof(exists: impl Fn(&str) -> bool) -> &'static str {
    ["/usr/sbin/lsof", "/usr/bin/lsof"]
        .into_iter()
        .find(|p| exists(p))
        .unwrap_or("lsof")
}

/// Pids in lsof `-Fpn` output whose cwd is `dir` or under it.
pub fn rooted_in_lsof(out: &str, dir: &str) -> Vec<u32> {
    let mut pid = None;
    let mut found = vec![];
    for l in out.lines() {
        if let Some(p) = l.strip_prefix('p') {
            pid = p.parse().ok();
        } else if let (Some(n), Some(p)) = (l.strip_prefix('n'), pid)
            && (n == dir || n.starts_with(&format!("{dir}/")))
        {
            found.push(p);
        }
    }
    found
}

/// Processes on this machine, other than this one, whose cwd is `dir` or under it.
pub fn rooted_in(dir: &Path) -> Vec<u32> {
    // lsof and /proc report physical paths.
    let dir = std::fs::canonicalize(dir).unwrap_or_else(|_| dir.to_path_buf());
    let dir = dir.to_string_lossy();
    let me = std::process::id();
    let mut pids = if cfg!(target_os = "linux") {
        let inside = |c: &str| c == dir || c.starts_with(&format!("{dir}/"));
        Procs::read()
            .0
            .into_iter()
            .filter(|(_, p)| !p.deleted && p.cwd.as_deref().is_some_and(inside))
            .map(|(pid, _)| pid)
            .collect()
    } else {
        std::process::Command::new(lsof_path())
            .args(["-a", "-d", "cwd", "-Fpn"])
            .output()
            .map(|o| rooted_in_lsof(&String::from_utf8_lossy(&o.stdout), &dir))
            .unwrap_or_default()
    };
    pids.retain(|&p| p != me);
    pids.sort_unstable();
    pids
}

/// What an open-file probe saw: `holders` have their cwd or an open file under the dir;
/// `unseen` are same-uid processes whose cwd and fds could not be read (non-dumpable: an
/// ssh-agent, a browser sandbox helper) and whose command line and environment do not name
/// the dir either. Other uids' unreadable processes — hardened system daemons — never
/// land here. A caller reports or fails closed on them; they never count as holders.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Probe {
    pub holders: Vec<u32>,
    pub unseen: Vec<u32>,
}

/// Processes on this machine, other than this one, with their cwd or any open file under
/// `dir`. Linux reads `/proc`'s fd links; macOS reads one global `lsof` table. Fails closed:
/// a path that does not resolve or a table that could not be read whole is an Err, never
/// "unused". Other users' processes are skipped: these dirs are the user's own agents'. A
/// same-user process whose fds cannot be read is a holder when its argv or environment names
/// the dir (Chrome's `--user-data-dir=`), else `unseen`. Memory maps of closed files are not
/// seen.
pub async fn open_in(dir: &Path) -> Result<Probe, String> {
    let dir = std::fs::canonicalize(dir)
        .map_err(|e| format!("open-file probe of {}: {e}", dir.display()))?;
    if cfg!(target_os = "linux") {
        let probe = dir.clone();
        return tokio::task::spawn_blocking(move || linux_open_in(&probe))
            .await
            .map_err(|e| format!("open-file probe of {}: {e}", dir.display()))?
            .map_err(|e| format!("open-file probe of {}: {e}", dir.display()));
    }
    let cmd = lsof_table();
    // Tests run in parallel and each reads the whole system table: on a loaded runner the
    // concurrent lsofs outlast BLOCK_MAX. One at a time keeps every probe's own 30s enough.
    #[cfg(test)]
    let _one_at_a_time = {
        static LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
        LOCK.lock().await
    };
    let out = crate::kill::limited(cmd, BLOCK_MAX)
        .await
        .map_err(|e| format!("open-file probe of {}: {e}", dir.display()))?;
    // With no selection lsof has no "no matches" exit: anything but success is a partial table.
    if !out.status.success() {
        return Err(format!(
            "open-file probe of {}: lsof {}: {}",
            dir.display(),
            out.status,
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    open_in_lsof(
        &String::from_utf8_lossy(&out.stdout),
        &dir.to_string_lossy(),
        std::process::id(),
    )
    .map(|holders| Probe {
        holders,
        unseen: Vec::new(),
    })
    .map_err(|e| format!("open-file probe of {}: {e}", dir.display()))
}

/// The `lsof` that lists every open file. `-n -P` keep socket addresses and ports numeric:
/// otherwise each peer address is a reverse DNS lookup, and a resolver that does not answer
/// held one probe for 180 s on a macOS runner (0.7 s with the flags; #1367).
fn lsof_table() -> tokio::process::Command {
    let mut cmd = tokio::process::Command::new(lsof_path());
    cmd.args(["-w", "-n", "-P", "-Fpn"]);
    cmd
}

/// The pids other than `me` with a file under `dir` in an `lsof -Fpn` table. A table that
/// does not list `me` (which always has files open) is partial, and proves nothing.
fn open_in_lsof(out: &str, dir: &str, me: u32) -> Result<Vec<u32>, String> {
    let mine = format!("p{me}");
    if !out.lines().any(|l| l == mine) {
        return Err("lsof table does not list this process: partial".into());
    }
    let mut pids = rooted_in_lsof(out, dir);
    pids.retain(|&p| p != me);
    Ok(pids)
}

/// Whether a NUL-separated argv or environment blob names `dir` or a path under it
/// (`--user-data-dir=<dir>/profile`, `HOME=<dir>`); never a sibling such as `<dir>-2`.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn blob_names_dir(blob: &[u8], dir: &str) -> bool {
    blob.split(|&b| b == 0).any(|arg| {
        let arg = String::from_utf8_lossy(arg);
        arg.match_indices(dir)
            .any(|(i, _)| arg[i + dir.len()..].chars().next().is_none_or(|c| c == '/'))
    })
}

/// Whether a `/proc/*/status` body names `uid` as real and effective owner: ours may hold
/// our dirs, a setuid binary runs as its owner. No `Uid:` line fails closed as ours (#438).
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub(crate) fn uid_owned(status: &str, uid: &str) -> bool {
    status
        .lines()
        .find_map(|l| l.strip_prefix("Uid:"))
        .is_none_or(|u| u.split_whitespace().take(2).all(|x| x == uid))
}

#[cfg(target_os = "linux")]
fn linux_open_in(dir: &Path) -> Result<Probe, String> {
    use std::io::ErrorKind;
    let dir = dir.to_string_lossy();
    let me = std::process::id();
    // SAFETY: getuid has no preconditions and cannot fail.
    let uid = unsafe { libc::getuid() }.to_string();
    // Real and effective uid both this user's: a process that may hold this user's dirs.
    // An unreadable status fails closed as ours.
    let mine = |pid: u32| match std::fs::read_to_string(format!("/proc/{pid}/status")) {
        Ok(st) => uid_owned(&st, &uid),
        Err(_) => true,
    };
    let mut probe = Probe::default();
    let mut saw_me = false;
    for e in std::fs::read_dir("/proc").map_err(|e| format!("/proc: {e}"))? {
        let e = e.map_err(|e| format!("/proc: {e}"))?;
        let Some(pid) = e.file_name().to_str().and_then(|n| n.parse::<u32>().ok()) else {
            continue;
        };
        if pid == me {
            saw_me = true;
            continue;
        }
        let mut hit = false;
        let mut unreadable = false;
        let mut look = |r: std::io::Result<bool>, what: &str| -> Result<(), String> {
            match r {
                Ok(h) => hit |= h,
                // ESRCH: the process exited mid-probe (`/proc/<pid>/maps` says so, not ENOENT).
                Err(e)
                    if e.kind() == ErrorKind::NotFound || e.raw_os_error() == Some(libc::ESRCH) => {
                }
                Err(e) if e.kind() == ErrorKind::PermissionDenied => unreadable |= mine(pid),
                Err(e) => return Err(format!("pid {pid} {what}: {e}")),
            }
            Ok(())
        };
        look(
            std::fs::read_link(format!("/proc/{pid}/cwd"))
                .map(|p| inside(&p.to_string_lossy(), &dir)),
            "cwd",
        )?;
        // A fd closed between listing and reading is gone, not a holder.
        look(
            std::fs::read_dir(format!("/proc/{pid}/fd")).map(|fds| {
                fds.flatten().any(|fd| {
                    std::fs::read_link(fd.path()).is_ok_and(|p| inside(&p.to_string_lossy(), &dir))
                })
            }),
            "fds",
        )?;
        // A binary run from the directory, or a library mapped from it: neither is a cwd or an fd.
        look(
            std::fs::read_link(format!("/proc/{pid}/exe")).map(|p| {
                let p = p.to_string_lossy();
                inside(p.strip_suffix(" (deleted)").unwrap_or(&p), &dir)
            }),
            "exe",
        )?;
        look(
            std::fs::read_to_string(format!("/proc/{pid}/maps")).map(|maps| {
                maps.lines().any(|l| {
                    // `addr perms offset dev inode  path`: the first `/` starts the path.
                    l.find('/').is_some_and(|i| {
                        let p = &l[i..];
                        inside(p.strip_suffix(" (deleted)").unwrap_or(p), &dir)
                    })
                })
            }),
            "maps",
        )?;
        if !hit && unreadable {
            let named = ["cmdline", "environ"].iter().any(|f| {
                std::fs::read(format!("/proc/{pid}/{f}")).is_ok_and(|b| blob_names_dir(&b, &dir))
            });
            if named {
                hit = true;
            } else {
                probe.unseen.push(pid);
            }
        }
        if hit {
            probe.holders.push(pid);
        }
    }
    // An empty or foreign /proc (not mounted, another pid namespace) lists nobody: no proof.
    if !saw_me {
        return Err("/proc does not list this process: no process table".into());
    }
    probe.holders.sort_unstable();
    probe.unseen.sort_unstable();
    Ok(probe)
}

#[cfg(not(target_os = "linux"))]
fn linux_open_in(_dir: &Path) -> Result<Probe, String> {
    Ok(Probe::default())
}

/// Waits up to `max` for every process rooted in `dir` to leave; what is still there after.
/// A pane's own hooks (a statusline script) outlive the pane by a second or so: a retire hook
/// that refuses a tree with processes in it would refuse a tree that is about to be free.
pub async fn wait_free(dir: &Path, max: std::time::Duration) -> Vec<u32> {
    let end = tokio::time::Instant::now() + max;
    loop {
        let d = dir.to_path_buf();
        let left = tokio::task::spawn_blocking(move || rooted_in(&d))
            .await
            .unwrap_or_default();
        if left.is_empty() || tokio::time::Instant::now() >= end {
            return left;
        }
        tokio::time::sleep(std::time::Duration::from_millis(250)).await;
    }
}

/// The working directory of a live process on this machine.
pub fn cwd_of(pid: u32) -> Option<String> {
    if cfg!(target_os = "linux") {
        return std::fs::read_link(format!("/proc/{pid}/cwd"))
            .ok()
            .map(|p| p.to_string_lossy().into_owned());
    }
    let out = std::process::Command::new(lsof_path())
        .args(["-a", "-p", &pid.to_string(), "-d", "cwd", "-Fn"])
        .output()
        .ok()?;
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .find_map(|l| l.strip_prefix('n').map(str::to_string))
}

/// `lsof -Fpn` output → pid → path of each `n` line (one per pid with `-d cwd`).
fn parse_lsof_cwds(s: &str) -> BTreeMap<u32, String> {
    let (mut out, mut pid) = (BTreeMap::new(), None);
    for l in s.lines() {
        if let Some(p) = l.strip_prefix('p') {
            pid = p.parse().ok();
        } else if let (Some(n), Some(p)) = (l.strip_prefix('n'), pid) {
            out.insert(p, n.to_string());
        }
    }
    out
}

/// How long the deleted-file probe may take before the scan goes on without it.
const DELETED_MAX: std::time::Duration = std::time::Duration::from_secs(10);

/// The deleted files `pids` keep open: one bounded read for all of them. `None` when it did not
/// answer, and then nothing is judged from it.
pub async fn deleted_files(pids: &[u32]) -> Option<HashMap<u32, Vec<Deleted>>> {
    if cfg!(target_os = "linux") {
        let pids = pids.to_vec();
        return tokio::time::timeout(
            DELETED_MAX,
            tokio::task::spawn_blocking(move || linux_deleted(&pids)),
        )
        .await
        .ok()?
        .ok();
    }
    let list: Vec<String> = pids.iter().map(u32::to_string).collect();
    let mut cmd = tokio::process::Command::new(lsof_path());
    // -n -P: no host or port name lookups, which can stall for minutes (#1367).
    cmd.args([
        "-n",
        "-P",
        "-w",
        "-a",
        "-p",
        &list.join(","),
        "+L1",
        "-Fpfatsn",
    ]);
    let out = crate::kill::limited(cmd, DELETED_MAX).await.ok()?;
    // lsof exits 1 when nothing matches.
    matches!(out.status.code(), Some(0 | 1))
        .then(|| parse_lsof_deleted(&String::from_utf8_lossy(&out.stdout)))
}

/// The regular files in an `lsof +L1 -Fpfatsn` table.
fn parse_lsof_deleted(s: &str) -> HashMap<u32, Vec<Deleted>> {
    let mut out: HashMap<u32, Vec<Deleted>> = HashMap::new();
    let mut pid = None;
    let (mut regular, mut file) = (false, Deleted::default());
    // A closing `p` flushes the last file.
    for l in s.lines().chain(["p"]) {
        let (field, value) = l.split_at(l.len().min(1));
        if matches!(field, "p" | "f") {
            let done = std::mem::take(&mut file);
            if let Some(pid) = pid
                && std::mem::take(&mut regular)
            {
                out.entry(pid).or_default().push(done);
            }
        }
        match field {
            "p" => pid = value.parse().ok(),
            "a" => file.writes = matches!(value, "w" | "u"),
            "t" => regular = value == "REG",
            "s" => file.size = value.parse().unwrap_or(0),
            "n" => file.path = value.to_string(),
            _ => {}
        }
    }
    out
}

/// The same from `/proc/<pid>/fd`; an unreadable process holds nothing that can be named.
fn linux_deleted(pids: &[u32]) -> HashMap<u32, Vec<Deleted>> {
    let mut out: HashMap<u32, Vec<Deleted>> = HashMap::new();
    for &pid in pids {
        let Ok(fds) = std::fs::read_dir(format!("/proc/{pid}/fd")) else {
            continue;
        };
        for fd in fds.flatten() {
            let Ok(link) = std::fs::read_link(fd.path()) else {
                continue;
            };
            let link = link.to_string_lossy();
            let Some(path) = link.strip_suffix(" (deleted)") else {
                continue;
            };
            // Shared memory is no disk.
            if path.starts_with("/memfd:") || path.starts_with("/dev/") {
                continue;
            }
            let Some(meta) = std::fs::metadata(fd.path()).ok().filter(|m| m.is_file()) else {
                continue;
            };
            let writes = std::fs::read_to_string(format!(
                "/proc/{pid}/fdinfo/{}",
                fd.file_name().to_string_lossy()
            ))
            .ok()
            .and_then(|info| {
                let flags = info.lines().find_map(|l| l.strip_prefix("flags:"))?;
                u32::from_str_radix(flags.trim(), 8).ok()
            })
            .is_some_and(|flags| flags & 0o3 != 0);
            out.entry(pid).or_default().push(Deleted {
                path: path.to_string(),
                size: meta.len(),
                writes,
            });
        }
    }
    out
}

/// `procs` with every cwd it can have: /proc gives them on Linux; elsewhere (macOS `ps` has
/// none) `lsof`'s answer fills them in. `None` when no cwd can be read: then no worktree is
/// known to be empty.
pub fn with_cwds(mut procs: Procs, lsof: impl FnOnce() -> Option<String>) -> Option<Procs> {
    if procs.0.values().any(|p| p.cwd.is_some()) {
        return Some(procs);
    }
    let cwds = parse_lsof_cwds(&lsof()?);
    if cwds.is_empty() {
        return None;
    }
    for (pid, cwd) in cwds {
        if let Some(p) = procs.0.get_mut(&pid) {
            p.cwd = Some(cwd);
        }
    }
    Some(procs)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scan::tests::procs;

    #[test]
    fn lsofs_deleted_files_parse_by_process() {
        let out = "p60\nf1\naw\ntREG\ns4096\nn/gone/log\nf2\nar\ntCHR\nn/dev/null\np61\nf3\nar\ntREG\ns10\nn/tmp/x\n";
        let found = parse_lsof_deleted(out);
        let file = |path: &str, size, writes| Deleted {
            path: path.into(),
            size,
            writes,
        };
        assert_eq!(found[&60], vec![file("/gone/log", 4096, true)]);
        assert_eq!(found[&61], vec![file("/tmp/x", 10, false)]);
    }

    #[test]
    fn a_failed_cwd_read_makes_no_process_table() {
        assert!(with_cwds(procs(&[(60, 1, 60, "server")]), || None).is_none());
        assert!(
            with_cwds(procs(&[(60, 1, 60, "server")]), || Some(String::new())).is_none(),
            "an empty lsof answer is a failed read, not proof every cwd is unknown"
        );
        let filled = with_cwds(procs(&[(60, 1, 60, "server")]), || {
            Some("p60\nn/repo\n".into())
        })
        .unwrap();
        assert_eq!(filled.0[&60].cwd.as_deref(), Some("/repo"));
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn a_process_running_a_binary_from_the_dir_holds_it() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = std::fs::canonicalize(tmp.path()).unwrap();
        // Named `sleep`: a multicall coreutils picks its program from argv[0] and exits otherwise.
        let bin = dir.join("sleep");
        // A child copies it, never this process: see `write_script`.
        let cp = std::process::Command::new("cp")
            .arg("/bin/sleep")
            .arg(&bin)
            .status();
        assert!(cp.unwrap().success());
        let mut child = std::process::Command::new(&bin)
            .arg("30")
            .current_dir("/")
            .spawn()
            .unwrap();
        assert!(
            child.try_wait().unwrap().is_none(),
            "the child is still running"
        );
        let probe = open_in(&dir).await;
        let _ = child.kill();
        let _ = child.wait();
        assert_eq!(probe.unwrap().holders, vec![child.id()]);
    }

    #[test]
    fn an_unreadable_process_holds_a_dir_its_argv_or_environment_names() {
        let dir = "/h/.cache/dv-1-shots";
        let chrome = b"chrome\0--type=renderer\0--user-data-dir=/h/.cache/dv-1-shots/p\0";
        assert!(blob_names_dir(chrome, dir));
        assert!(blob_names_dir(b"HOME=/x\0XDG=/h/.cache/dv-1-shots\0", dir));
        assert!(!blob_names_dir(b"ssh-agent\0-D\0", dir));
        assert!(
            !blob_names_dir(b"x\0--dir=/h/.cache/dv-1-shots-2\0", dir),
            "a sibling is not the dir"
        );
    }

    #[cfg(target_os = "macos")]
    #[tokio::test]
    async fn the_open_file_table_looks_up_no_host_or_port_name() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let mut cmd = lsof_table();
        // This process's sockets only: the flags are under test, not the machine's table.
        cmd.args(["-a", "-iTCP", "-p", &std::process::id().to_string()]);
        let out = cmd.output().await.unwrap();
        let out = String::from_utf8_lossy(&out.stdout);
        assert!(out.contains(&format!("n127.0.0.1:{port}\n")), "{out}");
    }

    #[test]
    fn an_open_file_table_without_this_process_proves_nothing() {
        let out = "p10\nn/w/a\np42\nn/bin/x\n";
        assert_eq!(open_in_lsof(out, "/w/a", 42), Ok(vec![10]));
        assert!(
            open_in_lsof(out, "/w/a", 7).is_err(),
            "a table missing this very process is partial"
        );
        assert!(open_in_lsof("", "/w/a", 7).is_err());
    }

    #[test]
    fn lsof_cwds_under_a_dir_name_their_pids() {
        let out = "p10\nfcwd\nn/w/a\np11\nfcwd\nn/w/a/sub\np12\nfcwd\nn/w/ab\np13\nfcwd\nn/x\n";
        assert_eq!(rooted_in_lsof(out, "/w/a"), vec![10, 11]);
    }

    #[tokio::test]
    async fn wait_free_returns_once_the_trees_processes_are_gone_and_names_those_that_stay() {
        let dir = tempfile::tempdir().unwrap();
        let start = |secs: &str| {
            tokio::process::Command::new("sleep")
                .arg(secs)
                .current_dir(dir.path())
                .kill_on_drop(true)
                .spawn()
                .unwrap()
        };
        let quick = start("1");
        let t = std::time::Instant::now();
        assert!(
            wait_free(dir.path(), std::time::Duration::from_secs(8))
                .await
                .is_empty()
        );
        assert!(
            t.elapsed() < std::time::Duration::from_secs(6),
            "{:?}",
            t.elapsed()
        );
        drop(quick);
        let stays = start("30");
        let left = wait_free(dir.path(), std::time::Duration::from_millis(600)).await;
        assert_eq!(left, vec![stays.id().unwrap()]);
    }

    #[test]
    fn lsof_is_found_by_absolute_path_when_the_supervisor_path_lacks_it() {
        assert_eq!(pick_lsof(|p| p == "/usr/sbin/lsof"), "/usr/sbin/lsof");
        assert_eq!(pick_lsof(|p| p == "/usr/bin/lsof"), "/usr/bin/lsof");
        assert_eq!(
            pick_lsof(|_| true),
            "/usr/sbin/lsof",
            "macOS keeps it in sbin"
        );
        assert_eq!(pick_lsof(|_| false), "lsof", "else whatever PATH finds");
    }

    #[test]
    fn uid_owned_counts_only_same_uid_procs_as_unseen() {
        let body = "Name:\tssh-agent\nUid:\t1000\t1000\t1000\t1000\n";
        // Ours and unreadable: lands in `unseen`, keeps the tree (#438).
        assert!(uid_owned(body, "1000"));
        // A hardened daemon of another uid is ignored, as the orphan `judge` does.
        assert!(!uid_owned("Uid:\t0\t0\t0\t0\n", "1000"));
        // A setuid binary's effective owner counts, not ours.
        assert!(!uid_owned("Uid:\t1000\t0\t0\t0\n", "1000"));
        // No `Uid:` line at all fails closed as ours.
        assert!(uid_owned("Name:\todd\n", "1000"));
    }
}
