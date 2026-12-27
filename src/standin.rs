//! A test stand-in: what an agent ran under a tmux server of its own, out of its own scratch,
//! to play an agent program (#1801). By name it is an agent, so `kill` and `retire` ask here
//! whether it is proven to be one agent's own leftover. Everything is read from the processes
//! themselves, never taken from a name, and what cannot be read proves nothing. Linux only: the
//! program file is not reported elsewhere, so everything stays refused there.
//!
//! A trial (#2571) is the same with a real agent program, whose file is not in the scratch. Only
//! `kill` asks for it (`Owner::trial`), and it takes more: the program works in the scratch,
//! the caller started the server, nobody is attached to it, and no agent of the fleet has that
//! conversation.

use std::collections::HashSet;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use chrono::{DateTime, Utc};

use crate::scan::{Procs, inside, real};
use crate::state::State;

/// Who would own a stand-in.
pub struct Owner<'a> {
    agent: &'a str,
    host: &'a str,
    state: &'a State,
    /// The agent's own scratch folders, resolved (`kill::scratch_ground`).
    scratch: Vec<String>,
    /// The worktrees assigned to it, resolved.
    trees: Vec<String>,
    /// What a real agent program on a trial server is proven by; `None`: none is.
    trial: Option<Trial>,
}

/// What `kill` knows beyond the processes, for a trial (#2571).
pub struct Trial {
    /// The caller's agent process.
    pub caller: u32,
    /// The host's data folder: its record of each agent's conversation, up or resting.
    pub data: PathBuf,
    /// The session a process says it runs.
    pub session_of: fn(u32) -> Result<Option<String>, String>,
}

impl<'a> Owner<'a> {
    /// `agent` on `host`, its scratch folders under `base`: its own and, after a rename (#711),
    /// those of its old names that nobody is up under.
    pub fn of(
        state: &'a State,
        host: &'a str,
        agent: &'a str,
        base: Option<&std::path::Path>,
    ) -> Self {
        let olds = state
            .renamed
            .iter()
            .filter(|(old, new)| *new == agent && !state.agents.contains_key(old))
            .map(|(old, _)| old.as_str());
        let scratch = base.map_or_else(Vec::new, |base| {
            std::iter::once(agent)
                .chain(olds)
                .filter_map(|a| crate::kill::scratch_ground(base, a))
                .collect()
        });
        let trees = state
            .assigned_worktree_details(host)
            .into_iter()
            .filter(|a| a.agent == agent && !a.borrowed && !a.in_place)
            .filter_map(|a| a.worktree.as_deref().map(real))
            .collect();
        Self {
            agent,
            host,
            state,
            scratch,
            trees,
            trial: None,
        }
    }

    pub fn trial(mut self, trial: Trial) -> Self {
        self.trial = Some(trial);
        self
    }

    /// Whether the marks in `pid`'s environment allow it to be this agent's. None are needed.
    /// `None`: the environment cannot be read.
    fn marks_allow(&self, pid: u32) -> Option<bool> {
        let marks = crate::scan::env_mark(pid)?;
        let other_job = marks.agent.is_some_and(|a| a != self.agent);
        let other_name = crate::scan::env_value(pid, "AGENT_FLEET_AGENT")
            .is_some_and(|a| a != self.agent && !self.agent.ends_with(&format!("/{a}")));
        let other_pane = marks.pane.is_some_and(|(session, pane)| {
            self.state.agents.iter().any(|(id, a)| {
                id != self.agent
                    && a.host == self.host
                    && a.pane.as_deref() == Some(pane.as_str())
                    && id.split('/').nth(1) == Some(session.as_str())
            })
        });
        Some(!(other_job || other_name || other_pane))
    }
}

/// One process of a proven tree, with its start: a pid can be given out again.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Member {
    pub pid: u32,
    pub started: DateTime<Utc>,
}

/// A proven tree: a tmux server and everything under it.
#[derive(Debug)]
pub struct Tree {
    pub server: u32,
    /// Children before their parents: the order to signal them in.
    pub members: Vec<Member>,
    /// Holds a real agent program, proven as a trial.
    pub trial: bool,
}

/// The paths of the unix sockets `pid` listens on.
#[cfg(target_os = "linux")]
fn listening(pid: u32) -> Option<Vec<String>> {
    let held: std::collections::HashSet<String> = std::fs::read_dir(format!("/proc/{pid}/fd"))
        .ok()?
        .filter_map(|fd| {
            let to = std::fs::read_link(fd.ok()?.path()).ok()?;
            let inode = to.to_str()?.strip_prefix("socket:[")?.strip_suffix(']')?;
            Some(inode.to_string())
        })
        .collect();
    let table = std::fs::read_to_string("/proc/net/unix").ok()?;
    Some(
        table
            .lines()
            .filter_map(|l| {
                // `Num RefCount Protocol Flags Type St Inode Path`; `00010000` listens.
                let f: Vec<&str> = l.split_whitespace().collect();
                (f.len() >= 8 && f[3] == "00010000" && held.contains(f[6]))
                    .then(|| real(&f[7..].join(" ")))
            })
            .collect(),
    )
}

#[cfg(not(target_os = "linux"))]
fn listening(_: u32) -> Option<Vec<String>> {
    None
}

fn is_tmux(pid: u32) -> bool {
    crate::scan::exe_of(pid)
        .is_some_and(|(exe, _)| std::path::Path::new(&exe).file_name() == Some("tmux".as_ref()))
}

/// How long a server has to say who is attached: a stopped one would keep `kill` for ever.
const ASK_WAIT: Duration = Duration::from_secs(5);

/// Whether somebody is attached to the server on `socket`, asked of the server itself. `None`:
/// it did not say.
fn attached(socket: &str) -> Option<bool> {
    let mut ask = std::process::Command::new("tmux");
    ask.args(["-S", socket, "list-clients"]).env_remove("TMUX");
    let out = crate::kill::limited_sync(ask, ASK_WAIT).ok()?;
    out.status.success().then_some(!out.stdout.is_empty())
}

/// Why `pid`, a real agent program on `server`, is no trial of `owner`'s; `Ok` when it is.
fn trial_of(
    procs: &Procs,
    pid: u32,
    server: u32,
    socket: &str,
    owner: &Owner<'_>,
) -> Result<(), String> {
    let Some(trial) = &owner.trial else {
        return Err("its program file is not in your scratch folder".into());
    };
    let cwd = procs.0.get(&pid).and_then(|p| p.cwd.as_deref());
    let cwd = cwd.ok_or("its working directory cannot be read")?;
    if !owner.scratch.iter().any(|d| inside(cwd, d)) {
        return Err("its working directory is not in your scratch folder".into());
    }
    let started = |p: u32| procs.0.get(&p).and_then(|x| x.started);
    // The server's own job mark: `own_job` never counts a multiplexer, which nothing signals.
    let job = crate::scan::env_mark(server).and_then(|m| m.agent);
    let mine = job.as_deref() == Some(owner.agent)
        || crate::kill::from_own_pane(server, trial.caller, &crate::scan::env_mark, &started);
    if !mine {
        return Err(
            "no record that you started the server: it carries neither your job mark nor your \
             pane's with a later start"
                .into(),
        );
    }
    // No record is nothing read (#902): an agent of this host has one there. The host's own
    // reader takes a missing file for no agent yet.
    let record = trial.data.join(crate::transcripts::SESSIONS);
    if !record.is_file() {
        return Err(
            "which conversations the fleet's agents have cannot be read: there is no record of \
             them here"
                .into(),
        );
    }
    // Read at each asking, so an agent that took it up meanwhile counts.
    let taken: HashSet<String> = crate::transcripts::read_sessions(&trial.data)
        .map_err(|e| format!("which conversations the fleet's agents have cannot be read: {e}"))?
        .into_values()
        .map(|s| s.id)
        .collect();
    let args = crate::scan::args_of(pid)?.ok_or("its command line cannot be read")?;
    let held = (trial.session_of)(pid)?;
    let mut named = args.split([' ', '=']).chain(held.as_deref());
    if named.any(|id| taken.contains(id)) {
        return Err("an agent of the fleet has that conversation".into());
    }
    match attached(socket) {
        Some(false) => Ok(()),
        Some(true) => Err("somebody is attached to its server".into()),
        None => Err("its server did not say whether somebody is attached".into()),
    }
}

/// The tree of the tmux server `server`, when all of it is proven `owner`'s: the server listens
/// only inside the owner's scratch; every process has its cwd in the scratch or an assigned
/// worktree, a readable environment with no other agent's mark, and a program file that is not
/// deleted; and each one `named` like an agent program runs under that server by its own `TMUX`,
/// from a file in the scratch or as a proven trial. One process that fails refuses all, with why.
fn prove(
    procs: &Procs,
    server: u32,
    owner: &Owner<'_>,
    named: &dyn Fn(u32) -> bool,
) -> Result<Tree, String> {
    let own = |path: &str| owner.scratch.iter().any(|d| inside(path, d));
    if owner.scratch.is_empty() {
        return Err("you have no scratch folder here".into());
    }
    if !is_tmux(server) {
        return Err("its multiplexer is not tmux".into());
    }
    let sockets = listening(server).ok_or("the server's sockets cannot be read")?;
    if sockets.is_empty() || !sockets.iter().all(|s| own(s)) {
        return Err("the server listens on a socket outside your scratch folder".into());
    }
    let mut members = Vec::new();
    let mut trial = false;
    for pid in procs.tree(server).into_iter().rev() {
        let p = procs
            .0
            .get(&pid)
            .ok_or("a process under the server is unread")?;
        if p.zombie {
            continue;
        }
        let mut proven = || -> Result<DateTime<Utc>, String> {
            let why = |w: &str| format!("pid {pid}: {w}");
            let (exe, deleted) =
                crate::scan::exe_of(pid).ok_or_else(|| why("its program file cannot be read"))?;
            let cwd = p.cwd.as_deref();
            let cwd = cwd.ok_or_else(|| why("its working directory cannot be read"))?;
            let placed = own(cwd) || owner.trees.iter().any(|t| inside(cwd, t));
            if deleted {
                return Err(why("its program file is deleted"));
            }
            if !placed {
                return Err(why("its working directory is not yours"));
            }
            if !owner.marks_allow(pid).unwrap_or(false) {
                return Err(why(
                    "its environment names another agent, or cannot be read",
                ));
            }
            if named(pid) {
                let tmux = crate::scan::env_value(pid, "TMUX")
                    .ok_or_else(|| why("it does not say which server it runs under"))?;
                let mut tmux = tmux.split(',');
                let socket = real(tmux.next().unwrap_or_default());
                if !sockets.contains(&socket)
                    || tmux.next().and_then(|p| p.parse().ok()) != Some(server)
                {
                    return Err(why("it runs under another server by its own word"));
                }
                if !own(&exe) {
                    trial_of(procs, pid, server, &socket, owner).map_err(|e| why(&e))?;
                    trial = true;
                }
            }
            p.started.ok_or_else(|| why("its start cannot be read"))
        };
        match proven() {
            Ok(started) => members.push(Member { pid, started }),
            // Gone since the table was read: there is nothing left to judge.
            Err(_) if !crate::scan::alive(pid) => {}
            Err(why) => return Err(why),
        }
    }
    Ok(Tree {
        server,
        members,
        trial,
    })
}

/// The tmux servers `pid` is or runs under, the nearest first.
fn servers_of(procs: &Procs, pid: u32) -> Vec<u32> {
    let mut at = pid;
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    while at > 1 && seen.insert(at) {
        if is_tmux(at) {
            out.push(at);
        }
        let Some(p) = procs.0.get(&at) else { break };
        at = p.ppid;
    }
    out
}

/// The proven tree that holds `pid`.
pub fn holding(
    procs: &Procs,
    pid: u32,
    owner: &Owner<'_>,
    named: &dyn Fn(u32) -> bool,
) -> Option<Tree> {
    let mut servers = servers_of(procs, pid).into_iter();
    servers.find_map(|s| prove(procs, s, owner, named).ok())
}

/// Why no tree holding `pid` is proven, for a `pid` on a multiplexer of its own.
pub fn why_not(
    procs: &Procs,
    pid: u32,
    owner: &Owner<'_>,
    named: &dyn Fn(u32) -> bool,
) -> Option<String> {
    let server = *servers_of(procs, pid).first()?;
    prove(procs, server, owner, named).err()
}

/// Every proven tree of `owner`'s.
pub fn all(procs: &Procs, owner: &Owner<'_>, named: &dyn Fn(u32) -> bool) -> Vec<Tree> {
    if owner.scratch.is_empty() {
        return Vec::new();
    }
    let mut servers: Vec<u32> = procs.0.keys().copied().filter(|&p| is_tmux(p)).collect();
    servers.sort_unstable();
    servers
        .into_iter()
        .filter_map(|s| prove(procs, s, owner, named).ok())
        .collect()
}

/// Read again right before a signal: `member` is still the same process of a tree of `server`
/// that is still proven.
pub fn still(server: u32, member: Member, owner: &Owner<'_>, named: &dyn Fn(u32) -> bool) -> bool {
    prove(&Procs::read(), server, owner, named).is_ok_and(|t| t.members.contains(&member))
}

/// Ends `tree`: TERM, then KILL what is left after `grace`, each signal only while `still`
/// holds. Says what it did.
pub async fn end(
    tree: &Tree,
    owner: &Owner<'_>,
    named: &(dyn Fn(u32) -> bool + Sync),
    grace: Duration,
) -> Vec<String> {
    let signal = |m: Member, sig: i32| {
        if still(tree.server, m, owner, named) {
            // lint-allow(proof): this module proves its own stand-ins, read again just above.
            // SAFETY: a plain signal to a pid just proven to be this process.
            unsafe { libc::kill(m.pid as i32, sig) };
        }
    };
    for &m in &tree.members {
        signal(m, libc::SIGTERM);
    }
    let end = Instant::now() + grace;
    while Instant::now() < end && tree.members.iter().any(|m| crate::scan::alive(m.pid)) {
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    for &m in &tree.members {
        if crate::scan::alive(m.pid) {
            signal(m, libc::SIGKILL);
        }
    }
    tokio::time::sleep(Duration::from_millis(100)).await;
    let now = Procs::read();
    let left: Vec<u32> = tree
        .members
        .iter()
        .filter(|m| {
            now.0
                .get(&m.pid)
                .is_some_and(|p| !p.zombie && p.started == Some(m.started))
        })
        .map(|m| m.pid)
        .collect();
    vec![if left.is_empty() {
        format!("ended the test stand-in under tmux server {}", tree.server)
    } else {
        format!(
            "a test stand-in under tmux server {} is not ended: pids {left:?} are still running",
            tree.server
        )
    }]
}

/// A scratch folder, a worktree and a tmux server with a stand-in in it, all real processes.
#[cfg(all(test, target_os = "linux"))]
pub(crate) mod stage {
    use std::path::{Path, PathBuf};
    use std::process::Command;
    use std::time::{Duration, Instant};

    pub const ME: &str = "agent:h/s/me";

    pub struct Stage {
        /// Ends the server, however the test ends. Before `dir`: the socket is in it.
        _watch: crate::test_watch::Watch,
        pub dir: tempfile::TempDir,
        pub scratch: PathBuf,
        pub tree: PathBuf,
        pub socket: PathBuf,
        pub server: u32,
        pub stand_in: u32,
    }

    /// Runs tmux with a clean environment, so the server carries no mark of whoever tests.
    pub fn tmux(socket: &Path, cwd: &Path, args: &[&str]) -> String {
        let out = Command::new("tmux")
            .env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap_or_default())
            .current_dir(cwd)
            .arg("-S")
            .arg(socket)
            .args(["-f", "/dev/null"])
            .args(args)
            .output()
            .unwrap();
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    }

    /// Whether tmux is here; CI requires it.
    pub fn has_tmux() -> bool {
        let there = Command::new("tmux").arg("-V").output().is_ok();
        assert!(
            there || std::env::var_os("AGENT_FLEET_REQUIRE_TMUX").is_none(),
            "tmux is missing under AGENT_FLEET_REQUIRE_TMUX"
        );
        if !there {
            eprintln!("tmux unavailable: skipped");
        }
        there
    }

    pub fn until<T>(mut look: impl FnMut() -> Option<T>) -> T {
        let end = Instant::now() + Duration::from_secs(30);
        loop {
            if let Some(found) = look() {
                return found;
            }
            assert!(Instant::now() < end, "never came");
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    /// `scratch` is the folder the stand-in's program goes in; `linked` leaves that program a
    /// link to the system's shell, and `outside` puts the server's socket elsewhere.
    pub fn stage(scratch: Option<PathBuf>, linked: bool, outside: bool) -> Stage {
        stage_with(scratch, linked, outside, &[])
    }

    /// `stage`, the server started with `env` too.
    pub fn stage_with(
        scratch: Option<PathBuf>,
        linked: bool,
        outside: bool,
        env: &[(&str, &str)],
    ) -> Stage {
        let dir = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(dir.path()).unwrap();
        // Given a scratch folder, the server works inside it.
        let tree = scratch
            .as_ref()
            .map_or_else(|| root.join("tree"), |s| s.join("work"));
        let scratch = scratch.unwrap_or_else(|| root.join("scratch"));
        std::fs::create_dir_all(scratch.join("bin")).unwrap();
        std::fs::create_dir_all(&tree).unwrap();
        let scratch = std::fs::canonicalize(&scratch).unwrap();
        let program = scratch.join("bin/claude");
        if linked {
            std::os::unix::fs::symlink("/bin/bash", &program).unwrap();
        } else {
            // By a child, so no write handle of this process makes the exec fail.
            let copied = Command::new("cp").arg("/bin/bash").arg(&program).status();
            assert!(copied.unwrap().success());
        }
        let script = scratch.join("agent.sh");
        crate::write_script(&script, "while :; do sleep 600; done\n");
        let socket = if outside {
            root.join("t.sock")
        } else {
            scratch.join("t.sock")
        };
        let watch = crate::test_watch::Watch::new();
        watch.tmux(&socket);
        watch.folder(&root);
        let run = format!("exec '{}' '{}'", program.display(), script.display());
        let out = Command::new("tmux")
            .env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap_or_default())
            .envs(env.iter().copied())
            .current_dir(&tree)
            .arg("-S")
            .arg(&socket)
            .args(["-f", "/dev/null", "new-session", "-d", "-s", "s", &run])
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
        let server: u32 = tmux(&socket, &tree, &["display", "-p", "#{pid}"])
            .parse()
            .unwrap();
        let stand_in = until(|| {
            let procs = crate::scan::Procs::read();
            // Its `sleep` shows that the script runs.
            procs.tree(server).into_iter().find(|p| {
                procs.0.get(p).is_some_and(|x| x.name == "claude") && procs.tree(*p).len() > 1
            })
        });
        Stage {
            dir,
            scratch,
            tree,
            socket,
            server,
            stand_in,
            _watch: watch,
        }
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::stage::{ME, Stage, has_tmux, stage, stage_with, tmux, until};
    use super::*;

    fn owner<'a>(s: &Stage, state: &'a State) -> Owner<'a> {
        Owner {
            agent: ME,
            host: "h",
            state,
            scratch: vec![s.scratch.display().to_string()],
            trees: vec![s.tree.display().to_string()],
            trial: None,
        }
    }

    fn proven(s: &Stage, state: &State) -> Option<Tree> {
        let names = crate::kill::names().unwrap();
        let named = |p: u32| crate::kill::is_agent_program(&names, p);
        holding(&Procs::read(), s.stand_in, &owner(s, state), &named)
    }

    /// One more window of the server, started by `args`, once its process is there.
    fn window(s: &Stage, args: &[&str]) {
        let mut all = vec!["new-window", "-d", "-P", "-F", "#{pane_pid}"];
        all.extend_from_slice(args);
        all.push("exec sleep 600");
        let pid: u32 = tmux(&s.socket, &s.tree, &all).parse().unwrap();
        until(|| (Procs::read().0.get(&pid)?.name == "sleep").then_some(()));
    }

    #[tokio::test]
    async fn a_stand_in_of_the_agents_own_is_proven_and_ended() {
        if !has_tmux() {
            return;
        }
        let s = stage(None, false, false);
        let state = State::default();
        let names = crate::kill::names().unwrap();
        assert!(
            crate::kill::never_killable(&names, s.stand_in).is_some(),
            "by name it is an agent"
        );
        let tree = proven(&s, &state).expect("proven");
        assert_eq!(tree.server, s.server);
        assert!(tree.members.iter().any(|m| m.pid == s.stand_in));
        assert_eq!(
            tree.members.last().unwrap().pid,
            s.server,
            "the server last"
        );
        let named = |p: u32| crate::kill::is_agent_program(&names, p);
        let note = end(&tree, &owner(&s, &state), &named, Duration::from_secs(5)).await;
        assert!(note[0].starts_with("ended"), "{note:?}");
        for m in &tree.members {
            until(|| {
                Procs::read()
                    .0
                    .get(&m.pid)
                    .is_none_or(|p| p.zombie)
                    .then_some(())
            });
        }
    }

    #[test]
    fn a_program_or_a_socket_outside_the_scratch_refuses() {
        if !has_tmux() {
            return;
        }
        let state = State::default();
        assert!(proven(&stage(None, true, false), &state).is_none(), "exe");
        assert!(
            proven(&stage(None, false, true), &state).is_none(),
            "socket"
        );
        let s = stage(None, false, false);
        std::fs::remove_file(s.scratch.join("bin/claude")).unwrap();
        assert!(proven(&s, &state).is_none(), "a deleted program");
    }

    #[test]
    fn a_window_that_may_be_someone_elses_refuses_the_whole_tree() {
        if !has_tmux() {
            return;
        }
        let state = State::default();
        let s = stage(None, false, false);
        window(&s, &[]);
        assert!(proven(&s, &state).is_some(), "a window of its own");
        let elsewhere = s.dir.path().join("elsewhere");
        std::fs::create_dir(&elsewhere).unwrap();
        window(&s, &["-c", elsewhere.to_str().unwrap()]);
        assert!(proven(&s, &state).is_none(), "a directory elsewhere");
        for mark in [
            "AGENT_FLEET_JOB=agent:h/s/other",
            "AGENT_FLEET_AGENT=agent:h/s/other",
        ] {
            let s = stage(None, false, false);
            window(&s, &["-e", mark]);
            assert!(proven(&s, &state).is_none(), "{mark}");
        }
    }

    #[test]
    fn a_pane_the_fleet_registered_to_another_agent_refuses() {
        if !has_tmux() {
            return;
        }
        let s = stage(None, false, false);
        window(&s, &["-e", "HERDR_SESSION=s", "-e", "HERDR_PANE_ID=w:1"]);
        let at = |id: &str| {
            let mut state = State::default();
            let agent = serde_json::json!({ "host": "h", "kind": "claude", "pane": "w:1",
                "state": "working", "since": "2026-01-01T00:00:00Z" });
            state
                .agents
                .insert(id.into(), serde_json::from_value(agent).unwrap());
            state
        };
        assert!(proven(&s, &at("agent:h/s/other")).is_none());
        // The maker's own pane is what a stand-in started from its shell carries.
        assert!(proven(&s, &at(ME)).is_some());
    }

    /// A trial as #2571 had it: the program's file is not in the scratch. Its server carries the
    /// mark `job`, works in the scratch and, unless `outside`, listens there.
    fn trial(job: &str, outside: bool) -> (tempfile::TempDir, Stage) {
        let dir = tempfile::tempdir().unwrap();
        let scratch = dir.path().to_path_buf();
        let env = [("AGENT_FLEET_JOB", job)];
        (dir, stage_with(Some(scratch), true, outside, &env))
    }

    fn asks(s: &Stage, taken: &[&str], held: fn(u32) -> Result<Option<String>, String>) -> String {
        let state = State::default();
        let data = tempfile::tempdir().unwrap();
        save(data.path(), taken);
        let owner = owner(s, &state).trial(Trial {
            caller: std::process::id(),
            data: data.path().to_path_buf(),
            session_of: held,
        });
        judged(s, &Procs::read(), &owner)
    }

    /// The host's record, an agent for each conversation of `taken`.
    fn save(data: &std::path::Path, taken: &[&str]) {
        let all: serde_json::Map<String, serde_json::Value> = taken
            .iter()
            .enumerate()
            .map(|(i, id)| {
                let session = serde_json::json!({"id": id, "kind": "x"});
                (format!("agent:h/s/{i}"), session)
            })
            .collect();
        let text = serde_json::to_string(&all).unwrap();
        std::fs::write(data.join(crate::transcripts::SESSIONS), text).unwrap();
    }

    fn judged(s: &Stage, procs: &Procs, owner: &Owner<'_>) -> String {
        let names = crate::kill::names().unwrap();
        let named = |p: u32| crate::kill::is_agent_program(&names, p);
        why_not(procs, s.stand_in, owner, &named).unwrap_or_default()
    }

    const NO_RECORD: fn(u32) -> Result<Option<String>, String> = |_| Ok(None);

    #[test]
    fn a_trial_on_the_agents_own_server_is_proven_and_each_proof_is_needed() {
        if !has_tmux() {
            return;
        }
        let (_dir, s) = trial(ME, false);
        assert_eq!(asks(&s, &["other"], NO_RECORD), "", "every proof holds");
        // `retire` asks for no trial.
        assert!(proven(&s, &State::default()).is_none());

        let why = asks(&s, &["held-one"], |_| Ok(Some("held-one".into())));
        assert!(why.contains("has that conversation"), "{why}");
        let why = asks(&s, &[], |_| Err("its session record cannot be read".into()));
        assert!(why.contains("session record"), "{why}");

        let state = State::default();
        let data = tempfile::tempdir().unwrap();
        std::fs::write(data.path().join(crate::transcripts::SESSIONS), "{").unwrap();
        let unread = owner(&s, &state).trial(Trial {
            caller: std::process::id(),
            data: data.path().to_path_buf(),
            session_of: NO_RECORD,
        });
        let why = judged(&s, &Procs::read(), &unread);
        assert!(why.contains("sessions.json"), "{why}");

        let empty = tempfile::tempdir().unwrap();
        let none = owner(&s, &state).trial(Trial {
            caller: std::process::id(),
            data: empty.path().to_path_buf(),
            session_of: NO_RECORD,
        });
        let why = judged(&s, &Procs::read(), &none);
        assert!(why.contains("there is no record"), "{why}");

        let mut procs = Procs::read();
        procs.0.get_mut(&s.stand_in).unwrap().cwd = None;
        let why = judged(&s, &procs, &owner(&s, &state));
        assert!(why.contains("working directory cannot be read"), "{why}");

        let mut client = std::process::Command::new("tmux")
            .arg("-S")
            .arg(&s.socket)
            .args(["-C", "attach", "-t", "s"])
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::null())
            .spawn()
            .unwrap();
        until(|| (!tmux(&s.socket, &s.tree, &["list-clients"]).is_empty()).then_some(()));
        let why = asks(&s, &[], NO_RECORD);
        drop(client.stdin.take());
        client.wait().unwrap();
        assert!(why.contains("somebody is attached"), "{why}");
    }

    /// A server that takes the question and never answers: not proven, and `kill` comes back.
    #[test]
    fn a_server_that_does_not_answer_counts_as_did_not_say() {
        if !has_tmux() {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("t.sock");
        let _silent = std::os::unix::net::UnixListener::bind(&socket).unwrap();
        let asked = Instant::now();
        assert_eq!(attached(socket.to_str().unwrap()), None);
        assert!(asked.elapsed() < ASK_WAIT * 3, "{:?}", asked.elapsed());
    }

    #[test]
    fn a_trial_not_started_by_the_agent_or_placed_elsewhere_is_refused() {
        if !has_tmux() {
            return;
        }
        let (_dir, s) = trial("agent:h/s/nobody-else", false);
        let why = asks(&s, &[], NO_RECORD);
        // Another agent's job mark refuses before the start is asked for.
        assert!(why.contains("names another agent"), "{why}");

        let (_dir, s) = trial("", false);
        let why = asks(&s, &[], NO_RECORD);
        assert!(why.contains("no record that you started"), "{why}");

        let (_dir, s) = trial(ME, true);
        let why = asks(&s, &[], NO_RECORD);
        assert!(why.contains("socket outside"), "{why}");

        // In the agent's worktree, which a scripted stand-in may use, and not its scratch.
        let s = stage_with(None, true, false, &[("AGENT_FLEET_JOB", ME)]);
        let why = asks(&s, &[], NO_RECORD);
        assert!(why.contains("not in your scratch folder"), "{why}");
    }
}
