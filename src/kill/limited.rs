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

/// SIGKILL to every live descendant of `pid`, found by parent links. A caller-group child has no
/// group of its own to killpg; its grandchildren would be orphaned (#234).
/// ponytail: a descendant already reparented to init (double fork) is out of reach.
fn kill_descendants(pid: u32) {
    let Ok(t) = super::table() else { return };
    let mut found = vec![pid];
    let mut i = 0;
    while i < found.len() {
        let parent = found[i];
        found.extend(t.iter().filter(|(_, p)| p.ppid == parent).map(|(&k, _)| k));
        i += 1;
    }
    for d in found.into_iter().skip(1) {
        // SAFETY: kill only sends a signal.
        unsafe { libc::kill(d as i32, libc::SIGKILL) };
    }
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
            if let (false, Some(pid)) = (grouped, pid) {
                kill_descendants(pid);
            }
            let killed = if grouped {
                "its process group"
            } else {
                "the child and its descendants"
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
        let pid: i32 = wrote.trim().parse().unwrap();
        // The signalled grandchild is a zombie for a breath before init reaps it.
        for _ in 0..50 {
            // SAFETY: kill(0) sends no signal, it only probes.
            if unsafe { libc::kill(pid, 0) } == -1
                && std::io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH)
            {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        panic!("the backgrounded grandchild outlived its process group");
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
        let pid: i32 = std::fs::read_to_string(&mark)
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        for _ in 0..50 {
            // SAFETY: kill(0) sends no signal, it only probes.
            if unsafe { libc::kill(pid, 0) } == -1
                && std::io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH)
            {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        panic!("the grandchild outlived a dropped limited call");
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
