//! Stopping what a retire, a clean or an orphan proof found: one proved process attempt, or a
//! recorded group while its leader stands, each refused for a protected pid and for one that ran
//! before the fleet (#2968).

use std::collections::{HashMap, HashSet};

use chrono::{DateTime, Utc};

use super::{Procs, before_fleet, descendants, fleet_pids, inside, real, table_wait};

/// What a stopper asks before signalling: whether outside proof protects this pid in this table.
pub type Protect<'a> = dyn Fn(&Procs, u32) -> bool + Send + Sync + 'a;

/// A process still rooted in a worktree that a retire or a clean stops.
#[derive(Debug, Clone, PartialEq)]
pub struct Leftover {
    pub pid: u32,
    /// Tells the process from a later one that reused its pid.
    pub started: Option<DateTime<Utc>>,
    pub command: String,
}

/// Seconds between TERM and KILL for leftovers, as `agent-fleet kill`'s default.
pub const GRACE: std::time::Duration = std::time::Duration::from_secs(5);

/// Descendants of still-proved leftovers that stayed inside one of their process groups. A
/// descendant that left the group — a mux pane in the server's own session, a setsid'd daemon —
/// is a tree of its own. The fleet's own pids and anything under them are never signalled,
/// whatever the parentage says.
fn sweep_group(
    procs: &Procs,
    them: &[&Leftover],
    extra: &mut Vec<Leftover>,
    signalled: &mut HashSet<u32>,
    protected: &(dyn Fn(&Procs, u32) -> bool + Send + Sync),
) {
    let guarded = fleet_pids(procs);
    let groups: HashSet<u32> = them
        .iter()
        .filter_map(|l| procs.0.get(&l.pid).and_then(|p| p.pgid))
        .collect();
    let mut leak: HashMap<u32, String> = them.iter().map(|l| (l.pid, String::new())).collect();
    descendants(procs, &mut leak);
    for pid in leak.keys().copied() {
        let Some(p) = procs.0.get(&pid) else { continue };
        if signalled.contains(&pid)
            || them.iter().any(|l| l.pid == pid)
            || p.zombie
            || p.started.is_none()
            || p.pgid.is_none_or(|g| !groups.contains(&g))
            || guarded.contains(&pid)
            || procs.under_any(pid, &guarded)
            || protected(procs, pid)
        {
            continue;
        }
        signalled.insert(pid);
        // SAFETY: kill only sends a signal; this pid is a descendant of a proved leftover in
        // one of their process groups, and fleet-owned processes are excluded above.
        unsafe { libc::kill(pid as i32, libc::SIGTERM) };
        extra.push(Leftover {
            pid,
            started: p.started,
            command: p.args.clone().unwrap_or_else(|| p.name.clone()),
        });
    }
}

/// TERM, then KILL after `grace`, each of `them` still in `dir`, plus the descendants still
/// inside one's own process group — a proved leftover's group-mates are the same leak
/// wherever they run, so they are matched by identity (pid + start) instead of cwd, and the
/// sweep re-runs while one stands so a post-snapshot fork is not a pardon. A descendant that
/// made its own session or group — a mux pane, a setsid'd daemon — is a tree of its own and
/// is never signalled, as are the fleet's own pids and anything under them. The table is
/// re-read before each signal, and a pid whose start time changed (reused) is never hit.
/// `Err` when one survives: the worktree then stays.
#[cfg(test)]
pub async fn stop(
    them: &[Leftover],
    dir: &str,
    grace: std::time::Duration,
) -> Result<String, String> {
    let no_protect = |_: &Procs, _: u32| false;
    stop_guarded(them, dir, grace, &no_protect).await
}

/// `stop`, with `protected` naming a pid the proof outside this function may not signal (a
/// live keep's cover). A protected named leftover refuses the whole
/// stop before TERM; the group sweep honors it too.
pub async fn stop_guarded(
    them: &[Leftover],
    dir: &str,
    grace: std::time::Duration,
    protected: &(dyn Fn(&Procs, u32) -> bool + Send + Sync),
) -> Result<String, String> {
    let asked = |procs: &Procs, pid: u32| protected(procs, pid) || before_fleet(procs, pid);
    let protected: &(dyn Fn(&Procs, u32) -> bool + Send + Sync) = &asked;
    let dir = &real(dir);
    let still = |procs: &Procs, l: &Leftover| {
        procs.0.get(&l.pid).is_some_and(|p| {
            p.started.is_some()
                && p.started == l.started
                && p.cwd.as_deref().is_some_and(|c| inside(c, dir))
        })
    };
    // SAFETY: kill only sends a signal; every pid signalled just passed `still` — same
    // process (pid + start time), still rooted in `dir` — so a recycled pid is never hit.
    let signal = |pid: u32, sig| unsafe { libc::kill(pid as i32, sig) };
    let read = || async {
        table_wait()
            .await
            .ok_or_else(|| "processes unknown: no cwd readable".to_string())
    };
    // Identity for the children swept up below: cwd outside `dir` was never their proof, so
    // they are matched by pid + start alone. A zombie is already dead (an init late to reap
    // is not "still runs"), and no start time means identity cannot be proved — no signal.
    let same = |procs: &Procs, l: &Leftover| {
        procs
            .0
            .get(&l.pid)
            .is_some_and(|p| !p.zombie && p.started.is_some() && p.started == l.started)
    };
    let now = read().await?;
    let them: Vec<&Leftover> = them.iter().filter(|l| still(&now, l)).collect();
    if let Some(l) = them.iter().find(|l| protected(&now, l.pid)) {
        return Err(format!(
            "pid {} is covered by a keep or ran before the fleet; stopped nothing",
            l.pid
        ));
    }
    let mut extra: Vec<Leftover> = Vec::new();
    let mut signalled: HashSet<u32> = HashSet::new();
    for l in &them {
        signal(l.pid, libc::SIGTERM);
    }
    sweep_group(&now, &them, &mut extra, &mut signalled, protected);
    let deadline = std::time::Instant::now() + grace;
    let mut left = them.clone();
    let mut left_x = extra.clone();
    while !(left.is_empty() && left_x.is_empty()) && std::time::Instant::now() < deadline {
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        let now = read().await?;
        left.retain(|l| still(&now, l));
        // A leftover still standing may have forked since the last read — its young are the
        // same leak; the one-shot snapshot that missed them is not a pardon.
        sweep_group(&now, &left, &mut extra, &mut signalled, protected);
        left_x = extra.iter().filter(|l| same(&now, l)).cloned().collect();
    }
    let now = read().await?;
    let mut killed: HashSet<u32> = HashSet::new();
    for l in &left {
        if still(&now, l) && !protected(&now, l.pid) {
            signal(l.pid, libc::SIGKILL);
            killed.insert(l.pid);
        }
    }
    for l in &left_x {
        if same(&now, l) && !protected(&now, l.pid) {
            signal(l.pid, libc::SIGKILL);
            killed.insert(l.pid);
        }
    }
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    let now = read().await?;
    let survived = left
        .iter()
        .find(|l| still(&now, l))
        .map(|l| l.pid)
        .or_else(|| left_x.iter().find(|l| same(&now, l)).map(|l| l.pid));
    if let Some(pid) = survived {
        return Err(format!("pid {pid} still runs"));
    }
    let said: Vec<String> = them
        .iter()
        .map(|l| {
            if killed.contains(&l.pid) {
                return format!("{} KILL", l.pid);
            }
            // Same pid, same start, but no longer in `dir`: it left, no signal took it.
            let moved = now.0.get(&l.pid).is_some_and(|p| p.started == l.started);
            let how = if moved { "left" } else { "TERM" };
            format!("{} {how}", l.pid)
        })
        .chain(extra.iter().map(|l| {
            let how = if killed.contains(&l.pid) {
                "KILL"
            } else {
                "TERM"
            };
            format!("{} {how}", l.pid)
        }))
        .collect();
    Ok(format!("stopped {}", said.join(", ")))
}

/// Stop processes selected by a proof outside this function, identity-checked by pid and start
/// time before every signal, plus the descendants still inside one's own process group. No
/// start time or a zombie means no signal; one fleet-owned target means nothing is signalled.
#[cfg(test)]
pub async fn stop_identified(
    them: &[Leftover],
    grace: std::time::Duration,
) -> Result<String, String> {
    let no_protect = |_: &Procs, _: u32| false;
    stop_identified_guarded(them, grace, &no_protect).await
}

/// `stop_identified`, with `protected` naming a pid the proof outside this function may not
/// signal (a live keep's cover). Both the targets and the group
/// members swept up with them honor it.
pub async fn stop_identified_guarded(
    them: &[Leftover],
    grace: std::time::Duration,
    protected: &(dyn Fn(&Procs, u32) -> bool + Send + Sync),
) -> Result<String, String> {
    stop_identified_proven(them, grace, protected, &HashSet::new()).await
}

/// `stop_identified_guarded`, where the proof also covers the `agent-fleet` processes in
/// `proven` (test daemons, `retire::scratch_leaks`): they are not fleet-owned.
pub async fn stop_identified_proven(
    them: &[Leftover],
    grace: std::time::Duration,
    protected: &(dyn Fn(&Procs, u32) -> bool + Send + Sync),
    proven: &HashSet<u32>,
) -> Result<String, String> {
    stop_proved(them, grace, protected, proven, &HashSet::new()).await
}

/// `stop_identified_guarded`, where the proof also covers the pids in `lifted`, whatever they
/// are named: a tmux server a gone agent left in its scratch and what its panes run (#2567,
/// `retire::mux_left`). Nothing else may name one.
pub(crate) async fn stop_left_mux(
    them: &[Leftover],
    grace: std::time::Duration,
    protected: &(dyn Fn(&Procs, u32) -> bool + Send + Sync),
) -> Result<String, String> {
    let lifted = them.iter().map(|l| l.pid).collect();
    stop_proved(them, grace, protected, &HashSet::new(), &lifted).await
}

async fn stop_proved(
    them: &[Leftover],
    grace: std::time::Duration,
    protected: &(dyn Fn(&Procs, u32) -> bool + Send + Sync),
    proven: &HashSet<u32>,
    lifted: &HashSet<u32>,
) -> Result<String, String> {
    let asked = |procs: &Procs, pid: u32| protected(procs, pid) || before_fleet(procs, pid);
    let protected: &(dyn Fn(&Procs, u32) -> bool + Send + Sync) = &asked;
    if them.is_empty() {
        return Err("no processes named".into());
    }
    let read = || async {
        table_wait()
            .await
            .ok_or_else(|| "processes unknown: no cwd readable".to_string())
    };
    // Identity is pid + start time; a zombie has already exited and no start time proves nothing.
    let same = |procs: &Procs, l: &Leftover| {
        procs
            .0
            .get(&l.pid)
            .is_some_and(|p| !p.zombie && p.started.is_some() && p.started == l.started)
    };
    let now = read().await?;
    let mut guarded = fleet_pids(&now);
    guarded.retain(|pid| {
        !(lifted.contains(pid)
            || proven.contains(pid) && now.0.get(pid).is_some_and(|p| p.name == "agent-fleet"))
    });
    for l in them {
        if now.0.contains_key(&l.pid)
            && (guarded.contains(&l.pid) || now.under_any(l.pid, &guarded))
        {
            return Err(format!("pid {} is fleet-owned; stopped nothing", l.pid));
        }
    }
    if let Some(l) = them
        .iter()
        .find(|l| same(&now, l) && protected(&now, l.pid))
    {
        return Err(format!(
            "pid {} is covered by a keep or ran before the fleet; stopped nothing",
            l.pid
        ));
    }
    let targets: Vec<Leftover> = them.iter().filter(|l| same(&now, l)).cloned().collect();
    if targets.is_empty() {
        return Err("no proved process remains".into());
    }
    // SAFETY: kill only sends a signal; every target signalled below has just been matched by
    // pid and start time, so a pid reused after the proof is never hit.
    let signal = |pid: u32, sig| unsafe { libc::kill(pid as i32, sig) };
    for l in &targets {
        signal(l.pid, libc::SIGTERM);
    }
    let mut extra: Vec<Leftover> = Vec::new();
    let mut signalled: HashSet<u32> = HashSet::new();
    let target_refs: Vec<&Leftover> = targets.iter().collect();
    sweep_group(&now, &target_refs, &mut extra, &mut signalled, protected);
    let deadline = std::time::Instant::now() + grace;
    let mut left = targets.clone();
    let mut left_x = extra.clone();
    while !(left.is_empty() && left_x.is_empty()) && std::time::Instant::now() < deadline {
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        let now = read().await?;
        left.retain(|l| same(&now, l));
        // A target still standing may have forked since the last read — its young are the same
        // leak; the one-shot snapshot that missed them is not a pardon.
        let left_refs: Vec<&Leftover> = left.iter().collect();
        sweep_group(&now, &left_refs, &mut extra, &mut signalled, protected);
        left_x = extra.iter().filter(|l| same(&now, l)).cloned().collect();
    }
    let mut killed: HashSet<u32> = HashSet::new();
    if !left.is_empty() || !left_x.is_empty() {
        let now = read().await?;
        for l in left.iter().chain(&left_x) {
            if same(&now, l) && !protected(&now, l.pid) {
                signal(l.pid, libc::SIGKILL);
                killed.insert(l.pid);
            }
        }
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
        let now = read().await?;
        if let Some(l) = left.iter().chain(&left_x).find(|l| same(&now, l)) {
            return Err(format!("pid {} still runs", l.pid));
        }
    }
    let said: Vec<String> = targets
        .iter()
        .map(|l| {
            let how = if killed.contains(&l.pid) {
                "KILL"
            } else {
                "TERM"
            };
            format!("{} {how}", l.pid)
        })
        .chain(extra.iter().map(|l| {
            let how = if killed.contains(&l.pid) {
                "KILL"
            } else {
                "TERM"
            };
            format!("{} {how}", l.pid)
        }))
        .collect();
    Ok(format!("stopped {}", said.join(", ")))
}

/// TERM a `run --detach` group, then KILL after `grace`: by `pgid`, so a member the last
/// table missed still gets it. The first signal goes only while its leader is still the
/// recorded process (`started`); the KILL holds while any member the TERM saw stands —
/// pid + start + pgid pinned — since a live member keeps the group id from reuse, while
/// signalling a group id a dead leader's reuse could give a stranger would hit somebody
/// else's work.
#[cfg(test)]
pub async fn stop_group(
    pgid: u32,
    started: DateTime<Utc>,
    grace: std::time::Duration,
) -> Result<String, String> {
    let no_protect = |_: &Procs, _: u32| false;
    stop_group_guarded(pgid, started, grace, &no_protect).await
}

/// `stop_group`, with `protected` naming a member the proof outside this function may not
/// signal. The group signal is indivisible, so one protected member refuses the whole group.
pub async fn stop_group_guarded(
    pgid: u32,
    started: DateTime<Utc>,
    grace: std::time::Duration,
    protected: &(dyn Fn(&Procs, u32) -> bool + Send + Sync),
) -> Result<String, String> {
    let read = || async {
        table_wait()
            .await
            .ok_or_else(|| "processes unknown: no cwd readable".to_string())
    };
    let asked = |procs: &Procs, pid: u32| protected(procs, pid) || before_fleet(procs, pid);
    let protected: &(dyn Fn(&Procs, u32) -> bool + Send + Sync) = &asked;
    // The members standing at signal time, identity-pinned: while a member of a process
    // group lives the group exists and no new group can take its id, so a surviving member
    // — not the leader, which a TERM may take first — is what proves the group below. The
    // table is cwd-aware too: the stop functions' other path proofs need one.
    let first = read().await?;
    if !first
        .0
        .get(&pgid)
        .is_some_and(|p| p.started == Some(started))
    {
        return Err(format!(
            "group {pgid}: its leader is gone or the pid was reused"
        ));
    }
    let members: Vec<(u32, DateTime<Utc>)> = first
        .0
        .iter()
        .filter(|(_, p)| p.pgid == Some(pgid) && !p.zombie)
        .filter_map(|(&pid, p)| p.started.map(|s| (pid, s)))
        .collect();
    if let Some((pid, _)) = members.iter().find(|(pid, _)| protected(&first, *pid)) {
        return Err(format!(
            "group {pgid}: pid {pid} is covered by a keep or ran before the fleet; stopped nothing"
        ));
    }
    // SAFETY: kill only sends a signal; the negative pid is the group itself.
    unsafe { libc::kill(-(pgid as i32), libc::SIGTERM) };
    let deadline = tokio::time::Instant::now() + grace;
    let mut how = "TERM";
    loop {
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        let now = read().await?;
        if !now.0.values().any(|p| p.pgid == Some(pgid) && !p.zombie) {
            break;
        }
        if tokio::time::Instant::now() >= deadline {
            // KILL while the group is still the recorded one: the leader stands, or a
            // member the TERM found still stands pinned by pid + start + pgid. A reused
            // group id never matches the snapshot — its members are other processes.
            let ours = now.0.get(&pgid).is_some_and(|p| p.started == Some(started))
                || members.iter().any(|(pid, s)| {
                    now.0
                        .get(pid)
                        .is_some_and(|p| !p.zombie && p.started == Some(*s) && p.pgid == Some(pgid))
                });
            let exposed = now
                .0
                .iter()
                .filter(|(_, p)| p.pgid == Some(pgid) && !p.zombie)
                .any(|(pid, _)| protected(&now, *pid));
            if exposed {
                return Err(format!(
                    "group {pgid}: a member is covered by a keep; KILL not sent"
                ));
            }
            if ours {
                // SAFETY: as above — a pinned survivor keeps the group the recorded one.
                unsafe { libc::kill(-(pgid as i32), libc::SIGKILL) };
                how = "KILL";
            }
            break;
        }
    }
    Ok(format!("stopped group {pgid} {how}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scan::alive;

    /// The pid a shell writes into `file`, once its whole line is there: the shell makes the
    /// file before it writes it (#1797).
    async fn announced(file: &std::path::Path) -> u32 {
        for _ in 0..20 {
            let text = std::fs::read_to_string(file).unwrap_or_default();
            if let Some((pid, _)) = text.split_once('\n') {
                return pid.parse().unwrap();
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        panic!("the group member did not announce itself");
    }

    /// A real `run --detach`-style group: TERM takes it while the leader is the recorded
    /// process; a group whose leader is gone is never signalled — its pgid may be a
    /// stranger's.
    #[cfg(unix)]
    #[tokio::test]
    async fn stop_group_signals_only_while_the_recorded_leader_stands() {
        use std::os::unix::process::CommandExt;
        let mut c = std::process::Command::new("sleep");
        c.arg("30")
            .process_group(0)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null());
        let mut child = c.spawn().unwrap();
        let pid = child.id();
        let started =
            tokio::task::spawn_blocking(move || Procs::read().0.get(&pid).and_then(|p| p.started))
                .await
                .unwrap()
                .unwrap();
        let line = stop_group(pid, started, std::time::Duration::from_secs(2))
            .await
            .unwrap();
        assert_eq!(line, format!("stopped group {pid} TERM"));
        let _ = child.wait();
        // The leader now gone, a second call signals nothing.
        let err = stop_group(pid, started, std::time::Duration::from_secs(1))
            .await
            .unwrap_err();
        assert!(err.contains("leader is gone"), "{err}");
    }

    /// A protected member vetoes the indivisible group signal before anything is sent.
    #[cfg(unix)]
    #[tokio::test]
    async fn stop_group_guarded_refuses_a_protected_member() {
        use std::os::unix::process::CommandExt;
        let mut c = std::process::Command::new("sleep");
        c.arg("30")
            .process_group(0)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null());
        let mut child = c.spawn().unwrap();
        let pid = child.id();
        let started = Procs::read().0.get(&pid).and_then(|p| p.started).unwrap();
        let protect = |_: &Procs, p: u32| p == pid;
        let err = stop_group_guarded(pid, started, std::time::Duration::from_secs(1), &protect)
            .await
            .unwrap_err();
        assert!(err.contains("covered by a keep"), "{err}");
        assert!(alive(pid), "the protected group was not signalled");
        let line = stop_group(pid, started, std::time::Duration::from_secs(2))
            .await
            .unwrap();
        assert_eq!(line, format!("stopped group {pid} TERM"));
        let _ = child.wait();
    }

    /// A member that ignores TERM keeps its group — and the group id — alive: the KILL
    /// still lands, pinned by the members the TERM saw, never by a leader already gone.
    #[cfg(unix)]
    #[tokio::test]
    async fn stop_group_kills_a_term_ignoring_member_after_the_leader_falls() {
        use std::os::unix::process::CommandExt;
        let dir = tempfile::tempdir().unwrap();
        let member_file = dir.path().join("member");
        // The member writes its own pid, after its trap: a TERM before that would end it (#2536).
        let script = format!(
            "sh -c 'trap \"\" TERM; echo $$ > \"$0\"; exec sleep 30' '{}' & exec sleep 30",
            member_file.display()
        );
        let mut c = std::process::Command::new("sh");
        c.args(["-c", &script])
            .process_group(0)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null());
        let mut child = c.spawn().unwrap();
        let pid = child.id();
        let until = std::time::Instant::now() + std::time::Duration::from_secs(30);
        let written = loop {
            let text = std::fs::read_to_string(&member_file).unwrap_or_default();
            if text.ends_with('\n') {
                break text;
            }
            assert!(std::time::Instant::now() < until, "the member wrote no pid");
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        };
        let member: u32 = written.trim().parse().unwrap();
        let started =
            tokio::task::spawn_blocking(move || Procs::read().0.get(&pid).and_then(|p| p.started))
                .await
                .unwrap()
                .unwrap();
        let line = stop_group(pid, started, std::time::Duration::from_millis(800))
            .await
            .unwrap();
        assert_eq!(line, format!("stopped group {pid} KILL"), "{line}");
        let _ = child.wait();
        // The member is init's to reap now: dead is what matters, zombie or gone.
        crate::wait_gone(member);
    }

    #[tokio::test]
    async fn stop_identified_terms_the_process_it_proved() {
        // Double-forked, as a real leaked process is: the test itself is inside the fleet's
        // tree, and a direct child must never pass the fleet-owned guard.
        let out = std::process::Command::new("sh")
            .args(["-c", "nohup sleep 30 >/dev/null 2>&1 & echo $!"])
            .output()
            .unwrap();
        assert!(out.status.success());
        let pid: u32 = String::from_utf8_lossy(&out.stdout).trim().parse().unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        let procs = Procs::read();
        let started = procs.0.get(&pid).and_then(|p| p.started);
        let got = stop_identified(
            &[Leftover {
                pid,
                started,
                command: "sleep 30".into(),
            }],
            std::time::Duration::from_secs(2),
        )
        .await
        .unwrap();
        assert!(got.contains(&format!("{pid} TERM")), "{got}");
        assert!(!alive(pid), "sleep was stopped before its thirty seconds");
    }

    /// #2567: a process the fleet protects by its name goes only through the call for a proved
    /// left-over multiplexer.
    #[tokio::test]
    async fn only_the_left_mux_stop_takes_a_process_named_like_an_agent() {
        // A link to a shell, not a script: a Mac names a process after its `argv[0]`, which for
        // a script is its interpreter.
        let dir = tempfile::tempdir().unwrap();
        let link = dir.path().join("claude");
        std::os::unix::fs::symlink("/bin/bash", &link).unwrap();
        let out = std::process::Command::new("sh")
            .args([
                "-c",
                "nohup \"$1\" -c 'while :; do sleep 1; done' >/dev/null 2>&1 & echo $!",
                "sh",
            ])
            .arg(&link)
            .output()
            .unwrap();
        let pid: u32 = String::from_utf8_lossy(&out.stdout).trim().parse().unwrap();
        // Until `nohup` has become the shell: a fixed wait is a race on a busy machine.
        let mut seen = Procs::read();
        for _ in 0..100 {
            if seen.0.get(&pid).is_some_and(|p| p.name == "claude") {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
            seen = Procs::read();
        }
        assert_eq!(seen.0[&pid].name, "claude");
        let started = seen.0[&pid].started;
        let them = [Leftover {
            pid,
            started,
            command: "claude".into(),
        }];
        let none = |_: &Procs, _: u32| false;
        let grace = std::time::Duration::from_secs(2);
        let refused = stop_identified_guarded(&them, grace, &none).await;
        assert!(refused.is_err_and(|e| e.contains("fleet-owned")));
        assert!(alive(pid));
        stop_left_mux(&them, grace, &none).await.unwrap();
        assert!(!alive(pid));
    }

    #[tokio::test]
    async fn stop_identified_guarded_refuses_a_protected_target() {
        let out = std::process::Command::new("sh")
            .args(["-c", "nohup sleep 30 >/dev/null 2>&1 & echo $!"])
            .output()
            .unwrap();
        assert!(out.status.success());
        let pid: u32 = String::from_utf8_lossy(&out.stdout).trim().parse().unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        let started = Procs::read().0.get(&pid).and_then(|p| p.started);
        let protect = |_: &Procs, p: u32| p == pid;
        let err = stop_identified_guarded(
            &[Leftover {
                pid,
                started,
                command: "sleep".into(),
            }],
            std::time::Duration::from_secs(1),
            &protect,
        )
        .await
        .unwrap_err();
        assert!(err.contains("covered by a keep"), "{err}");
        assert!(alive(pid), "the protected target was not signalled");
        let _ = stop_identified(
            &[Leftover {
                pid,
                started,
                command: "sleep".into(),
            }],
            std::time::Duration::from_secs(2),
        )
        .await;
    }

    #[tokio::test]
    async fn stop_identified_guarded_never_signals_a_protected_group_child() {
        let dir = tempfile::tempdir().unwrap();
        let child_file = dir.path().join("child");
        let script = format!(
            "nohup sh -c 'sleep 30 & echo $! > {}; exec sleep 30' >/dev/null 2>&1 & echo $!",
            child_file.display()
        );
        let out = std::process::Command::new("sh")
            .args(["-c", &script])
            .output()
            .unwrap();
        assert!(out.status.success());
        let pid: u32 = String::from_utf8_lossy(&out.stdout).trim().parse().unwrap();
        let child = announced(&child_file).await;
        let procs = Procs::read();
        let started = procs.0.get(&pid).and_then(|p| p.started);
        let protect = |_: &Procs, p: u32| p == child;
        let line = stop_identified_guarded(
            &[Leftover {
                pid,
                started,
                command: "sh".into(),
            }],
            std::time::Duration::from_secs(2),
            &protect,
        )
        .await
        .unwrap();
        let child_alive = alive(child);
        // Clean the protected child up after observing the guard, whatever the assertions say.
        let procs = Procs::read();
        let child_started = procs.0.get(&child).and_then(|p| p.started);
        let _ = stop_identified(
            &[Leftover {
                pid: child,
                started: child_started,
                command: "sleep".into(),
            }],
            std::time::Duration::from_secs(2),
        )
        .await;
        assert!(line.contains(&format!("{pid} TERM")), "{line}");
        assert!(!alive(pid));
        assert!(
            child_alive,
            "a protected descendant inside the proved group is never signalled"
        );
    }

    #[tokio::test]
    async fn stop_identified_sweeps_a_child_inside_the_proved_group() {
        let dir = tempfile::tempdir().unwrap();
        let child_file = dir.path().join("child");
        let script = format!(
            "nohup sh -c 'sleep 30 & echo $! > {}; exec sleep 30' >/dev/null 2>&1 & echo $!",
            child_file.display()
        );
        let out = std::process::Command::new("sh")
            .args(["-c", &script])
            .output()
            .unwrap();
        assert!(out.status.success());
        let pid: u32 = String::from_utf8_lossy(&out.stdout).trim().parse().unwrap();
        let child = announced(&child_file).await;
        let procs = Procs::read();
        let started = procs.0.get(&pid).and_then(|p| p.started);
        stop_identified(
            &[Leftover {
                pid,
                started,
                command: "sh".into(),
            }],
            std::time::Duration::from_secs(2),
        )
        .await
        .unwrap();
        assert!(!alive(pid));
        assert!(
            !alive(child),
            "a fork inside the proved process group is the same leak"
        );
    }
}
