//! `limited`: the process-group-timeout runner every timed hook and command goes through.

use anyhow::{Context, Result};

/// The error of a command that ran past its limit and was killed: what it did is unknown.
#[derive(Debug)]
pub struct TimedOut {
    limit: std::time::Duration,
    killed: &'static str,
}

impl std::fmt::Display for TimedOut {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let (secs, killed) = (self.limit.as_secs(), self.killed);
        write!(f, "timed out after {secs}s, {killed} killed")
    }
}

impl std::error::Error for TimedOut {}

/// `cmd` run to the end, or its whole process group killed after `limit`: the direct child
/// alone is never the whole story — a script's children outlive it and reparent to init, the
/// orphan a timed-out tool call used to leave (#230). `cmd` gets `kill_on_drop` and its own
/// process group (`process_group(0)`), and whatever stdio `.output()` would set.
pub async fn limited(
    mut cmd: tokio::process::Command,
    limit: std::time::Duration,
) -> Result<std::process::Output> {
    cmd.process_group(0);
    run(cmd, limit, true).await
}

/// `limited` for a sync caller (a `spawn_blocking` job, a CLI path): `cmd` in its own process
/// group, stdin null, both pipes drained on threads, the whole group killed past `limit` (#925).
/// `prs_with` and `worktree::git` share it, so the two bounded runs stay in step.
pub fn limited_sync(
    mut cmd: std::process::Command,
    limit: std::time::Duration,
) -> Result<std::process::Output> {
    use std::io::Read;
    use std::os::unix::process::CommandExt;
    let mut child = cmd
        .process_group(0)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .context("spawn")?;
    let drain = |mut p: Box<dyn Read + Send>| {
        std::thread::spawn(move || {
            let mut v = Vec::new();
            let _ = p.read_to_end(&mut v);
            v
        })
    };
    let o = drain(Box::new(child.stdout.take().unwrap()));
    let e = drain(Box::new(child.stderr.take().unwrap()));
    let start = std::time::Instant::now();
    // Backoff: a git read of a few ms must not wait out a fixed tick.
    let mut tick = std::time::Duration::from_millis(1);
    let status = loop {
        if let Some(s) = child.try_wait().context("wait")? {
            break s;
        }
        if start.elapsed() > limit {
            // The group, not just the child: its children hold the pipes open.
            // SAFETY: kill(2) on the child's own process group.
            unsafe { libc::kill(-(child.id() as i32), libc::SIGKILL) };
            let _ = child.kill();
            let _ = child.wait();
            let killed = "its process group";
            return Err(TimedOut { limit, killed }.into());
        }
        std::thread::sleep(tick);
        tick = (tick * 2).min(std::time::Duration::from_millis(50));
    };
    Ok(std::process::Output {
        status,
        stdout: o.join().unwrap_or_default(),
        stderr: e.join().unwrap_or_default(),
    })
}

/// The most a status line's command may print.
const FILED_CAP: u64 = 64 * 1024;

/// `cmd` fed `input`, its stdout collected: what a status line runs. Files, not pipes, so a
/// child it leaves behind cannot hold the caller, and input it never reads costs nothing. Past
/// `limit`, or when this process is told to stop (Claude Code cancels a running status line),
/// its whole process group is killed. `None` unless it exits 0 in time.
pub async fn limited_filed(
    mut cmd: tokio::process::Command,
    input: &[u8],
    limit: std::time::Duration,
) -> Option<Vec<u8>> {
    use std::io::{Read, Seek, Write};
    use tokio::signal::unix::{SignalKind, signal};
    let mut stdin = tempfile::tempfile().ok()?;
    stdin.write_all(input).ok()?;
    stdin.rewind().ok()?;
    let mut stdout = tempfile::tempfile().ok()?;
    let mut term = signal(SignalKind::terminate()).ok()?;
    let mut int = signal(SignalKind::interrupt()).ok()?;
    let mut hup = signal(SignalKind::hangup()).ok()?;
    cmd.process_group(0)
        .stdin(stdin)
        .stdout(stdout.try_clone().ok()?)
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true);
    let mut child = cmd.spawn().ok()?;
    let mut group = GroupKill::new(child.id());
    let status = tokio::select! {
        s = child.wait() => s.ok(),
        _ = tokio::time::sleep(limit) => None,
        _ = term.recv() => None,
        _ = int.recv() => None,
        _ = hup.recv() => None,
    };
    let Some(status) = status else {
        group.fire();
        let _ = child.wait().await;
        return None;
    };
    // Reaped: what it left running is the operator's own, and the pid may be recycled.
    group.0 = None;
    if !status.success() {
        return None;
    }
    stdout.rewind().ok()?;
    let mut out = Vec::new();
    stdout.take(FILED_CAP).read_to_end(&mut out).ok()?;
    Some(out)
}

/// Kills a process group on drop: `kill_on_drop` reaches the direct child only, so a dropped
/// `limited` future (a cancelled caller) would orphan the child's own children (#234).
/// Disarmed once the child is reaped, so a recycled pid is never signalled.
struct GroupKill(Option<i32>);

impl GroupKill {
    fn new(pid: Option<u32>) -> Self {
        Self(pid.map(|p| p as i32))
    }
    fn fire(&mut self) {
        if let Some(pid) = self.0.take() {
            // SAFETY: kill only sends a signal; the negative pid is the child's own
            // process group, never another tree's.
            unsafe { libc::kill(-pid, libc::SIGKILL) };
        }
    }
}

impl Drop for GroupKill {
    fn drop(&mut self) {
        self.fire();
    }
}

/// `limited`, but each of the child's stdout and stderr is truncated at `cap` bytes: a
/// runaway writer cannot fill the host's memory.
pub async fn limited_cap(
    mut cmd: tokio::process::Command,
    limit: std::time::Duration,
    cap: u64,
) -> Result<std::process::Output> {
    use tokio::io::AsyncReadExt;
    cmd.process_group(0);
    cmd.stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    cmd.kill_on_drop(true);
    let mut child = cmd.spawn().context("spawn")?;
    let mut group = GroupKill::new(child.id());
    let collect = async {
        let mut stdout = child.stdout.take().unwrap().take(cap);
        let mut stderr = child.stderr.take().unwrap().take(cap);
        let (mut o, mut e) = (Vec::new(), Vec::new());
        let (ro, re) = tokio::join!(stdout.read_to_end(&mut o), stderr.read_to_end(&mut e));
        ro.context("stdout")?;
        re.context("stderr")?;
        let status = child.wait().await.context("wait")?;
        group.0 = None; // reaped: the pid may be recycled
        Ok(std::process::Output {
            status,
            stdout: o,
            stderr: e,
        })
    };
    match tokio::time::timeout(limit, collect).await {
        Ok(out) => out,
        Err(_) => {
            group.fire();
            let killed = "its process group";
            Err(TimedOut { limit, killed }.into())
        }
    }
}

/// `limited`, but the child shares the caller's process group — the `retire` hook, which
/// holds the retire lock's fd: in its own group a signal sent to the caller's group (a
/// Ctrl-C, a group kill) would leave it running and holding the lock. A timeout then kills
/// the child alone — `kill_on_drop` — since there is no group of its own to killpg.
pub async fn limited_in_group(
    cmd: tokio::process::Command,
    limit: std::time::Duration,
) -> Result<std::process::Output> {
    run(cmd, limit, false).await
}

/// The bounds of the search for a hook's tree (#2433).
const ROUNDS: usize = 20;
const SEARCH: std::time::Duration = std::time::Duration::from_secs(2);

/// Processes held stopped, each with its start time. Every one gets its SIGKILL when this goes,
/// however that happens: one left stopped would be worse than one missed.
struct Held(Vec<(u32, chrono::DateTime<chrono::Utc>)>);

impl Held {
    /// Signals `pid` only while it is still the process that started then: never a group.
    fn signal(pid: u32, started: chrono::DateTime<chrono::Utc>, signal: libc::c_int) -> bool {
        // SAFETY: kill only sends a signal, to one pid just proven to be that process.
        crate::platform::started(pid) == Some(started)
            && unsafe { libc::kill(pid as i32, signal) } == 0
    }

    fn stop(&mut self, pid: u32, started: chrono::DateTime<chrono::Utc>) -> bool {
        let stopped = Self::signal(pid, started, libc::SIGSTOP);
        if stopped {
            self.0.push((pid, started));
        }
        stopped
    }

    /// Whether `pid` is one of them, and still the same process.
    fn has(&self, pid: u32) -> bool {
        let same = |&(p, at): &(u32, _)| p == pid && crate::platform::started(p) == Some(at);
        self.0.iter().any(same)
    }
}

impl Drop for Held {
    fn drop(&mut self) {
        // The last found first: no parent ends while a child of its own is still stopped.
        for &(pid, started) in self.0.iter().rev() {
            Self::signal(pid, started, libc::SIGKILL);
        }
    }
}

/// SIGKILL to `pid`, a child of this process not yet reaped, and to every live descendant of it,
/// found by parent links: a caller-group child has no group of its own to killpg, and its
/// grandchildren would be orphaned (#234). Each is stopped as it is found, so it forks no more,
/// and the table is read again until it shows nothing new. False when the bound ended the search:
/// what was found is killed all the same.
/// ponytail: a descendant already reparented to init (double fork) is out of reach.
fn kill_descendants(pid: u32, mut read: impl FnMut() -> crate::scan::Procs) -> bool {
    let mut held = Held(Vec::new());
    // No start time: it is gone, and its children with it are out of reach.
    let Some(started) = crate::platform::started(pid) else {
        return true;
    };
    held.stop(pid, started);
    let since = std::time::Instant::now();
    for _ in 0..ROUNDS {
        let table = read().0;
        let mut found = false;
        // To the end of this table: a child's child stands anywhere in it.
        loop {
            let new: Vec<_> = table
                .iter()
                .filter(|(k, p)| !p.zombie && !held.has(**k) && held.has(p.ppid))
                .filter_map(|(&k, p)| Some((k, p.started?)))
                .collect();
            let mut stopped = false;
            for (k, at) in new {
                stopped |= held.stop(k, at);
            }
            if !stopped {
                break;
            }
            found = true;
        }
        if !found {
            return true;
        }
        if since.elapsed() > SEARCH {
            break;
        }
    }
    false
}

async fn run(
    mut cmd: tokio::process::Command,
    limit: std::time::Duration,
    grouped: bool,
) -> Result<std::process::Output> {
    cmd.stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    cmd.kill_on_drop(true);
    let mut child = cmd.spawn().context("spawn")?;
    let pid = child.id();
    // Only a child in its own group has a group to kill.
    let mut group = GroupKill::new(pid.filter(|_| grouped));
    // The child stays ours while the timer runs: a timeout needs it alive to find its descendants.
    let collect = async {
        use tokio::io::AsyncReadExt;
        let (mut o, mut e) = (Vec::new(), Vec::new());
        let (mut so, mut se) = (child.stdout.take().unwrap(), child.stderr.take().unwrap());
        let (ro, re) = tokio::join!(so.read_to_end(&mut o), se.read_to_end(&mut e));
        ro.context("stdout")?;
        re.context("stderr")?;
        let status = child.wait().await.context("wait")?;
        Ok::<_, anyhow::Error>(std::process::Output {
            status,
            stdout: o,
            stderr: e,
        })
    };
    match tokio::time::timeout(limit, collect).await {
        Ok(out) => {
            group.0 = None; // reaped: the pid may be recycled
            out
        }
        Err(_) => {
            group.fire();
            let killed = match (grouped, pid) {
                (true, _) => "its process group",
                (false, Some(pid)) if !kill_descendants(pid, crate::scan::Procs::read) => {
                    "the child and the descendants found in time, maybe not all"
                }
                (false, _) => "the child and its descendants",
            };
            Err(TimedOut { limit, killed }.into())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn limited_sync_kills_the_group_past_the_limit_and_returns_output_before_it() {
        let mut c = std::process::Command::new("sh");
        c.args(["-c", "sleep 30 & wait"]);
        let t = std::time::Instant::now();
        let e = limited_sync(c, std::time::Duration::from_millis(300)).unwrap_err();
        assert!(format!("{e:#}").contains("timed out"), "{e:#}");
        assert!(t.elapsed() < std::time::Duration::from_secs(10));
        let mut c = std::process::Command::new("sh");
        c.args(["-c", "echo hi"]);
        let o = limited_sync(c, std::time::Duration::from_secs(10)).unwrap();
        assert_eq!(String::from_utf8_lossy(&o.stdout).trim(), "hi");
    }

    #[tokio::test]
    async fn a_timed_out_limited_call_kills_the_childs_whole_process_group() {
        let dir = tempfile::tempdir().unwrap();
        let mark = dir.path().join("grandchild");
        // A grandchild in the child's own group: what a timed-out Bash tool used to orphan.
        let mut cmd = tokio::process::Command::new("sh");
        cmd.arg("-c")
            .arg(format!("sleep 30 & echo $! > {}; wait", mark.display()));
        let err = limited(cmd, std::time::Duration::from_secs(3))
            .await
            .unwrap_err();
        assert!(err.to_string().contains("process group"), "{err}");
        // The mark may land a breath after the killpg on a loaded box — fork before kill is
        // usual, kill before fork is possible. If it never lands the group died so early it
        // could not even fork: the point is still made.
        let mut wrote = String::new();
        for _ in 0..100 {
            if let Ok(s) = std::fs::read_to_string(&mark) {
                wrote = s;
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
        if wrote.is_empty() {
            return;
        }
        crate::wait_gone(wrote.trim().parse().unwrap());
    }

    #[tokio::test]
    async fn a_dropped_limited_call_kills_the_childs_whole_process_group() {
        let dir = tempfile::tempdir().unwrap();
        let mark = dir.path().join("grandchild");
        let mut cmd = tokio::process::Command::new("sh");
        cmd.arg("-c")
            .arg(format!("sleep 30 & echo $! > {}; wait", mark.display()));
        // The caller gives up (a Ctrl-C handler, a cancelled select): the future is dropped.
        let _ = tokio::time::timeout(
            std::time::Duration::from_secs(2),
            limited(cmd, std::time::Duration::from_secs(60)),
        )
        .await;
        let pid = std::fs::read_to_string(&mark).unwrap();
        crate::wait_gone(pid.trim().parse().unwrap());
    }

    /// A script's tree, killed however the test ends: the script, and the pids it listed.
    struct Hook(std::process::Child, std::path::PathBuf);

    impl Hook {
        fn listed(&self) -> Vec<u32> {
            let said = std::fs::read_to_string(&self.1).unwrap_or_default();
            said.lines().filter_map(|l| l.parse().ok()).collect()
        }
    }

    impl Drop for Hook {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
            for pid in self.listed() {
                // SAFETY: kill only sends a signal; the pid is a sleep this test's script started.
                unsafe { libc::kill(pid as i32, libc::SIGKILL) };
            }
        }
    }

    /// #2433: runs `script`, in which `GO` blocks until told and `MARK` takes the pid it forks
    /// then; it is told right after the first read of the process table. Whatever it forked is
    /// gone when `kill_descendants` returns.
    fn forks_after_the_first_read(script: &str) {
        use std::os::unix::fs::OpenOptionsExt;
        let dir = tempfile::tempdir().unwrap();
        let (go, mark) = (dir.path().join("go"), dir.path().join("mark"));
        let made = std::process::Command::new("mkfifo").arg(&go).status();
        assert!(made.unwrap().success());
        let path = dir.path().join("hook.sh");
        let body = script.replace("GO", &go.display().to_string());
        crate::write_script(&path, &body.replace("MARK", &mark.display().to_string()));
        let hook = Hook(std::process::Command::new(&path).spawn().unwrap(), mark);
        // Time for it to start what it starts before it blocks.
        std::thread::sleep(std::time::Duration::from_millis(500));
        let mut told = false;
        let all = kill_descendants(hook.0.id(), || {
            let table = crate::scan::Procs::read();
            if !std::mem::replace(&mut told, true) {
                // Refused where nobody reads any more: a stopped script cannot fork.
                let open = std::fs::OpenOptions::new()
                    .write(true)
                    .custom_flags(libc::O_NONBLOCK)
                    .open(&go);
                if let Ok(mut pipe) = open {
                    std::io::Write::write_all(&mut pipe, b"go\n").unwrap();
                    let until = std::time::Instant::now() + std::time::Duration::from_secs(10);
                    while hook.listed().is_empty() && std::time::Instant::now() < until {
                        std::thread::sleep(std::time::Duration::from_millis(10));
                    }
                }
            }
            table
        });
        assert!(told && all);
        for pid in hook.listed() {
            crate::wait_gone(pid);
        }
    }

    #[test]
    fn what_the_hooks_shell_forks_after_the_read_does_not_outlive_it() {
        forks_after_the_first_read("#!/bin/sh\nread x < GO\nsleep 300 & echo $! > MARK\nwait\n");
    }

    #[test]
    fn what_a_child_of_the_hook_forks_after_the_read_does_not_outlive_it() {
        forks_after_the_first_read(
            "#!/bin/sh\n(read x < GO; sleep 300 & echo $! > MARK; wait) &\nwait\n",
        );
    }

    #[tokio::test]
    async fn a_timed_out_in_group_call_kills_the_childs_descendants() {
        let dir = tempfile::tempdir().unwrap();
        let mark = dir.path().join("grandchild");
        let script = dir.path().join("hook.sh");
        crate::write_script(
            &script,
            &format!("#!/bin/sh\nsleep 60 & echo $! > {}\nwait\n", mark.display()),
        );
        let e = limited_in_group(
            tokio::process::Command::new(&script),
            std::time::Duration::from_millis(500),
        )
        .await
        .unwrap_err();
        assert!(format!("{e:#}").contains("timed out"), "{e:#}");
        let pid: i32 = std::fs::read_to_string(&mark)
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        for _ in 0..50 {
            // SAFETY: kill(0) sends no signal, it only probes.
            if unsafe { libc::kill(pid, 0) } == -1 {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        panic!("the grandchild outlived a timed-out hook");
    }

    #[tokio::test]
    async fn a_hook_child_shares_the_callers_process_group() {
        // The retire hook must not detach: a signal sent to the caller's group reaches it.
        let mut c = tokio::process::Command::new("sh");
        c.args(["-c", "ps -o pgid= -p $$"]);
        let out = limited_in_group(c, std::time::Duration::from_secs(30))
            .await
            .unwrap();
        let theirs: i32 = String::from_utf8_lossy(&out.stdout).trim().parse().unwrap();
        // SAFETY: getpgrp cannot fail.
        assert_eq!(theirs, unsafe { libc::getpgrp() });
    }

    #[tokio::test]
    async fn a_limited_call_returns_a_finished_childs_output() {
        let mut cmd = tokio::process::Command::new("echo");
        cmd.arg("hello");
        let out = limited(cmd, std::time::Duration::from_secs(30))
            .await
            .unwrap();
        assert!(out.status.success());
        assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "hello");
    }
}
