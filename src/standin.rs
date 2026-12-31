//! A test stand-in: what an agent ran under a tmux server of its own, out of its own scratch,
//! to play an agent program (#1801). By name it is an agent, so `kill` and `retire` ask here
//! whether it is proven to be one agent's own leftover. Everything is read from the processes
//! themselves, never taken from a name, and what cannot be read proves nothing. Linux only: the
//! program file is not reported elsewhere, so everything stays refused there. Nor is a server
//! ended that somebody is attached to.
//!
//! A trial (#2571) is the same with a real agent program, whose file is not in the scratch. Only
//! `kill` asks for it (`Owner::trial`), and it takes more: the program works in the scratch,
//! the caller started the server, which says itself that nobody is attached, and no agent of the
//! fleet has that conversation. Where that cannot be told, the trial is refused (`not_the_fleets`).

use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use chrono::{DateTime, Utc};

use crate::program::Program;
use crate::program::account::Sessions;
use crate::scan::{Procs, inside, real};
use crate::state::State;
use crate::transcripts::Session;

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
    /// The sockets it listened on when it was proven, resolved.
    sockets: Vec<String>,
    /// It did not answer who is attached: it is not asked again, each time would wait.
    silent: AtomicBool,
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

/// Why somebody may be attached to a server that does not answer; `Ok` when nobody is. A person
/// is attached by a tmux of their own that has a terminal, and says on which socket. One
/// without a terminal, as a hung test leaves it waiting for the answer, holds nothing back.
fn unattached(procs: &Procs, server: u32, sockets: &[String]) -> Result<(), String> {
    // SAFETY: getuid has no precondition and cannot fail.
    let uid = unsafe { libc::getuid() };
    let under: HashSet<u32> = procs.tree(server).into_iter().collect();
    for (&pid, p) in &procs.0 {
        if under.contains(&pid)
            || p.zombie
            || crate::scan::mux_of(&p.name) != Some("tmux")
            || crate::platform::owner(pid).is_some_and(|o| o != uid)
            || crate::platform::on_terminal(pid) == Some(false)
        {
            continue;
        }
        let argv = crate::platform::argv(pid);
        let theirs = crate::platform::environ(pid)
            .and_then(|env| crate::scan::tmux_socket(&argv, &env, uid));
        match theirs {
            Some(s) if !sockets.contains(&real(&s)) => {}
            _ if !crate::scan::alive(pid) => {}
            Some(_) => {
                return Err(format!(
                    "the server does not answer, and tmux pid {pid} on a terminal is on its socket"
                ));
            }
            None => {
                return Err(format!(
                    "the server does not answer, and which socket tmux pid {pid} is on cannot \
                     be told"
                ));
            }
        }
    }
    Ok(())
}

/// Why `pid`, which runs `program`, may have a conversation of the fleet's; `Ok` when it has
/// none. Asked of a program that writes no record of its own conversation: then either its home
/// is in the scratch with all its conversations, or no agent of this host has one of `program`.
/// `sessions` is the host's record of them. Only where it cannot be told does the refusal name how
/// to end the server on `socket`.
fn not_the_fleets(
    pid: u32,
    program: &Program,
    owner: &Owner<'_>,
    sessions: &BTreeMap<String, Session>,
    socket: &str,
) -> Result<(), String> {
    crate::platform::environ(pid).ok_or("its environment cannot be read")?;
    let unknown = |why: &str| {
        Err(format!(
            "which conversation it has cannot be told: {why}. First look which conversation \
             runs in its pane. Only when it is none of the fleet's, and only as the one who \
             started that tmux server: `tmux -S {socket} kill-server`; otherwise ask your lead"
        ))
    };
    let own = |path: &Path| {
        owner
            .scratch
            .iter()
            .any(|d| inside(&path.to_string_lossy(), d))
    };
    let home = program
        .start
        .home
        .filter(|_| !program.conversations.is_empty())
        .and_then(|(var, _)| crate::scan::env_value(pid, var))
        .map(PathBuf::from)
        // A relative one is read from a folder the program may have left.
        .filter(|h| h.is_absolute())
        .and_then(|h| h.canonicalize().ok())
        .filter(|h| own(h));
    if let Some(home) = home {
        let mut seen = HashSet::new();
        let mut todo: Vec<PathBuf> = program.conversations.iter().map(|c| home.join(c)).collect();
        while let Some(path) = todo.pop() {
            if let Err(e) = path.symlink_metadata()
                && e.kind() == std::io::ErrorKind::NotFound
            {
                continue;
            }
            // Where a link leads. A link to nothing is unread too: the target may come.
            let Some(at) = path.canonicalize().ok().filter(|p| own(p)) else {
                return unknown(&format!(
                    "{} leads out of your scratch folder",
                    path.display()
                ));
            };
            let name = at.file_name().unwrap_or_default().to_string_lossy();
            if sessions.values().any(|s| name.contains(&s.id)) {
                return Err("an agent of the fleet has that conversation, or it is a copy".into());
            }
            if at.is_dir() && seen.insert(at.clone()) {
                let Ok(inner) =
                    std::fs::read_dir(&at).and_then(Iterator::collect::<Result<Vec<_>, _>>)
                else {
                    return unknown(&format!("{} cannot be read", at.display()));
                };
                todo.extend(inner.iter().map(std::fs::DirEntry::path));
            }
        }
        return Ok(());
    }
    // A kind the fleet does not know may be any program.
    let of_it = |kind: &str| kind == program.kind || Program::of(kind).is_none();
    let recorded = sessions.values().any(|s| of_it(&s.kind));
    // One that is up may have a conversation the host has not written down.
    let up = owner
        .state
        .agents
        .values()
        .any(|a| a.host == owner.host && a.kind.as_deref().is_none_or(of_it));
    if recorded || up {
        return unknown(&format!(
            "an agent of the fleet here may have one of {}, and this one has no home of its own \
             in your scratch folder",
            program.title
        ));
    }
    Ok(())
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
    let sessions = crate::transcripts::read_sessions(&trial.data)
        .map_err(|e| format!("which conversations the fleet's agents have cannot be read: {e}"))?;
    let name = procs.0.get(&pid).map_or("", |p| p.name.as_str());
    let program = Program::of_process(name).ok_or("which agent program it is cannot be told")?;
    let writes_record = program.account.sessions == Sessions::Claude;
    let args = crate::scan::args_of(pid)?.ok_or("its command line cannot be read")?;
    // Asked of every program: a record under its pid counts, whoever wrote it.
    let held = (trial.session_of)(pid)?;
    let mut named = args.split([' ', '=']).chain(held.as_deref());
    if named.any(|id| sessions.values().any(|s| s.id == id)) {
        return Err("an agent of the fleet has that conversation".into());
    }
    if !writes_record {
        not_the_fleets(pid, program, owner, &sessions, socket)?;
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
/// from a file in the scratch or as a proven trial; and nobody is attached. One process that
/// fails refuses all, with why.
///
/// `before` is the tree as it was first proven, when signals to it have begun: a server told to
/// end closes its socket while it still runs, and one that was silent is not asked again.
fn prove(
    procs: &Procs,
    server: u32,
    owner: &Owner<'_>,
    named: &dyn Fn(u32) -> bool,
    before: Option<&Tree>,
) -> Result<Tree, String> {
    let own = |path: &str| owner.scratch.iter().any(|d| inside(path, d));
    if owner.scratch.is_empty() {
        return Err("you have no scratch folder here".into());
    }
    if !is_tmux(server) {
        return Err("its multiplexer is not tmux".into());
    }
    let mut sockets: Vec<String> = crate::platform::listening(server)
        .ok_or("the server's sockets cannot be read")?
        .iter()
        .map(|s| real(&s.path))
        .collect();
    if let Some(before) = before.filter(|_| sockets.is_empty()) {
        sockets.clone_from(&before.sockets);
    }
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
            if crate::scan::before_fleet(procs, pid) {
                return Err(why("it ran before the fleet"));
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
    let mut silent = before.is_some_and(|b| b.silent.load(Ordering::Relaxed));
    // A trial's own rule has asked already, and takes no silence.
    if !trial {
        let said = (!silent).then(|| attached(&sockets[0])).flatten();
        match said {
            Some(true) => return Err("somebody is attached to its server".into()),
            Some(false) => {}
            None => {
                silent = true;
                unattached(procs, server, &sockets)?;
            }
        }
    }
    if let Some(before) = before {
        before.silent.store(silent, Ordering::Relaxed);
    }
    Ok(Tree {
        server,
        members,
        trial,
        sockets,
        silent: AtomicBool::new(silent),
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
    servers.find_map(|s| prove(procs, s, owner, named, None).ok())
}

/// Why no tree holding `pid` is proven, for a `pid` on a multiplexer of its own.
pub fn why_not(
    procs: &Procs,
    pid: u32,
    owner: &Owner<'_>,
    named: &dyn Fn(u32) -> bool,
) -> Option<String> {
    let server = *servers_of(procs, pid).first()?;
    prove(procs, server, owner, named, None).err()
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
        .filter_map(|s| prove(procs, s, owner, named, None).ok())
        .collect()
}

/// Read again right before a signal: `member` is still the same process, of `tree` that is
/// still proven. Once the server is gone nobody can be attached to it any more, and what it
/// left behind is the process that was proven under it; a real agent program is then spared.
pub fn still(tree: &Tree, member: Member, owner: &Owner<'_>, named: &dyn Fn(u32) -> bool) -> bool {
    let procs = Procs::read();
    let same = |m: &Member| {
        let p = procs.0.get(&m.pid);
        p.is_some_and(|p| !p.zombie && p.started == Some(m.started))
    };
    if !tree.members.contains(&member) || !same(&member) {
        return false;
    }
    if tree.members.iter().any(|m| m.pid == tree.server && same(m)) {
        return prove(&procs, tree.server, owner, named, Some(tree))
            .is_ok_and(|t| t.members.contains(&member));
    }
    !tree.trial
        && owner.marks_allow(member.pid) == Some(true)
        && !crate::scan::before_fleet(&procs, member.pid)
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
        if still(tree, m, owner, named) {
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

    use crate::test_watch::short_dir;

    pub const ME: &str = "agent:h/s/me";

    pub struct Stage {
        /// Ends the server, however the test ends. Before the folders: the socket is in them.
        _watch: crate::test_watch::Watch,
        _short: tempfile::TempDir,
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
        stage_of("claude", "", scratch, linked, outside, env)
    }

    /// `stage_with`, its program called `name` and started with `words` too.
    pub fn stage_of(
        name: &str,
        words: &str,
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
        let program = scratch.join("bin").join(name);
        if linked {
            std::os::unix::fs::symlink("/bin/bash", &program).unwrap();
        } else {
            // By a child, so no write handle of this process makes the exec fail.
            let copied = Command::new("cp").arg("/bin/bash").arg(&program).status();
            assert!(copied.unwrap().success());
        }
        let script = scratch.join("agent.sh");
        crate::write_script(&script, "while :; do sleep 600; done\n");
        // The socket is in the scratch, or outside it, and tmux reaches it by a short link: the
        // proof reads where the link leads.
        let short = short_dir();
        let link = short.path().join("s");
        std::os::unix::fs::symlink(if outside { &root } else { &scratch }, &link).unwrap();
        let socket = link.join("t.sock");
        let watch = crate::test_watch::Watch::new();
        watch.tmux(&socket);
        watch.folder(&root);
        watch.folder(short.path());
        let run = format!(
            "exec '{}' '{}' {words}",
            program.display(),
            script.display()
        );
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
                procs.0.get(p).is_some_and(|x| x.name == name) && procs.tree(*p).len() > 1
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
            _short: short,
        }
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::stage::{ME, Stage, has_tmux, stage, stage_of, stage_with, tmux, until};
    use super::*;
    use crate::program::Program;
    use crate::program::account::Sessions;
    use crate::test_watch::short_dir;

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
        for line in crate::since::tests::sparing() {
            let _line = crate::since::tests::pretend(line);
            assert!(proven(&s, &state).is_none(), "from before the fleet");
        }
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

    fn why(s: &Stage, state: &State) -> String {
        judged(s, &Procs::read(), &owner(s, state))
    }

    /// A tmux of the test's own on the server of `s`, away from the terminal of whoever tests.
    fn client(s: &Stage, before: &[&str], args: &[&str]) -> std::process::Child {
        std::process::Command::new("setsid")
            .args(before)
            .arg("tmux")
            .arg("-S")
            .arg(&s.socket)
            .args(args)
            .env_remove("TMUX")
            .env("TERM", "xterm")
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .unwrap()
    }

    /// A server that is stopped, until this is dropped: its cleanup would wait on it for ever.
    struct Stopped(u32);

    impl Stopped {
        fn new(pid: u32) -> Self {
            Self::signal(pid, "STOP");
            Self(pid)
        }

        fn signal(pid: u32, name: &str) {
            let line = format!("kill -{name} {pid}");
            let done = std::process::Command::new("sh")
                .args(["-c", &line])
                .status();
            assert!(done.unwrap().success(), "{line}");
        }
    }

    impl Drop for Stopped {
        fn drop(&mut self) {
            Self::signal(self.0, "CONT");
        }
    }

    #[test]
    fn a_stand_in_somebody_is_attached_to_is_spared() {
        if !has_tmux() {
            return;
        }
        let (s, state) = (stage(None, false, false), State::default());
        assert_eq!(why(&s, &state), "");
        let mut c = client(&s, &[], &["-C", "attach", "-t", "s"]);
        let clients = || tmux(&s.socket, &s.tree, &["list-clients"]);
        until(|| (!clients().is_empty()).then_some(()));
        let no = why(&s, &state);
        drop(c.stdin.take());
        c.wait().unwrap();
        assert!(no.contains("somebody is attached"), "{no}");
        until(|| clients().is_empty().then_some(()));
        assert_eq!(why(&s, &state), "", "nobody any more");
    }

    /// What a hung test leaves: a server that does not answer, and its own call still waiting
    /// for the answer. Its maker can end it, the server included.
    #[tokio::test]
    async fn a_silent_server_is_ended_unless_somebody_has_it_on_a_terminal() {
        if !has_tmux() {
            return;
        }
        let (s, state) = (stage(None, false, false), State::default());
        let stopped = Stopped::new(s.server);
        let mut waiting = client(&s, &[], &["list-sessions"]);
        let names = crate::kill::names().unwrap();
        let named = |p: u32| crate::kill::is_agent_program(&names, p);
        let owner = owner(&s, &state);
        let tree = holding(&Procs::read(), s.stand_in, &owner, &named).expect("proven");
        assert!(tree.silent.load(Ordering::Relaxed));
        let asked = Instant::now();
        let note = end(&tree, &owner, &named, Duration::from_secs(1)).await;
        assert!(note[0].starts_with("ended"), "{note:?}");
        assert!(
            asked.elapsed() < ASK_WAIT,
            "asked again: {:?}",
            asked.elapsed()
        );
        waiting.wait().unwrap();
        // Its pid may be another's by now.
        std::mem::forget(stopped);

        let s = stage(None, false, false);
        let attach = format!("tmux -S '{}' attach -t s", s.socket.display());
        // `script` gives it a terminal of its own.
        let mut person = std::process::Command::new("script")
            .args(["-qc", &attach, "/dev/null"])
            .env_remove("TMUX")
            .env("TERM", "xterm")
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::null())
            .spawn()
            .unwrap();
        until(|| (!tmux(&s.socket, &s.tree, &["list-clients"]).is_empty()).then_some(()));
        let stopped = Stopped::new(s.server);
        let no = why(&s, &state);
        drop(stopped);
        tmux(&s.socket, &s.tree, &["kill-server"]);
        drop(person.stdin.take());
        person.wait().unwrap();
        assert!(no.contains("on a terminal is on its socket"), "{no}");
    }

    /// The server goes first or closes its socket, and what is left was proven under it.
    #[tokio::test]
    async fn what_outlives_its_server_is_ended_too() {
        if !has_tmux() {
            return;
        }
        let (s, state) = (stage(None, false, false), State::default());
        let deaf = "trap '' HUP TERM; echo > deaf; while :; do sleep 1; done";
        let run = ["new-window", "-d", "-P", "-F", "#{pane_pid}", deaf];
        let pid: u32 = tmux(&s.socket, &s.tree, &run).parse().unwrap();
        until(|| s.tree.join("deaf").exists().then_some(()));
        let names = crate::kill::names().unwrap();
        let named = |p: u32| crate::kill::is_agent_program(&names, p);
        let owner = owner(&s, &state);
        let tree = holding(&Procs::read(), s.stand_in, &owner, &named).expect("proven");
        let deaf = *tree.members.iter().find(|m| m.pid == pid).unwrap();
        tmux(&s.socket, &s.tree, &["kill-server"]);
        until(|| (!crate::scan::alive(s.server)).then_some(()));
        assert!(still(&tree, deaf, &owner, &named), "proven under it");
        for line in crate::since::tests::sparing() {
            let _line = crate::since::tests::pretend(line);
            assert!(!still(&tree, deaf, &owner, &named), "from before the fleet");
        }
        let note = end(&tree, &owner, &named, Duration::from_secs(1)).await;
        assert!(note[0].starts_with("ended"), "{note:?}");
        assert!(!still(&tree, deaf, &owner, &named), "gone");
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
        // Short: a trial's server is asked by the path its socket really has.
        let dir = short_dir();
        let scratch = dir.path().to_path_buf();
        let env = [("AGENT_FLEET_JOB", job)];
        (dir, stage_with(Some(scratch), true, outside, &env))
    }

    fn asks(s: &Stage, taken: &[&str], held: fn(u32) -> Result<Option<String>, String>) -> String {
        let taken: Vec<_> = taken.iter().map(|&id| (id, "x")).collect();
        asks_of(s, &State::default(), &taken, held)
    }

    /// `asks`, the kind of each conversation of `taken` beside it.
    fn asks_of(
        s: &Stage,
        state: &State,
        taken: &[(&str, &str)],
        held: fn(u32) -> Result<Option<String>, String>,
    ) -> String {
        let data = tempfile::tempdir().unwrap();
        save(data.path(), taken);
        let owner = owner(s, state).trial(Trial {
            caller: std::process::id(),
            data: data.path().to_path_buf(),
            session_of: held,
        });
        judged(s, &Procs::read(), &owner)
    }

    /// The host's record, an agent for each conversation of `taken`.
    fn save(data: &std::path::Path, taken: &[(&str, &str)]) {
        let all: serde_json::Map<String, serde_json::Value> = taken
            .iter()
            .enumerate()
            .map(|(i, (id, kind))| {
                let session = serde_json::json!({"id": id, "kind": kind});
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
        let dir = short_dir();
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

    /// A program that keeps its conversations in a home of its own, and one that writes a record.
    fn programs() -> (&'static Program, &'static Program) {
        let all = crate::program::all();
        let of = |is: &dyn Fn(&Program) -> bool| *all.iter().find(|p| is(p)).unwrap();
        (
            of(&|p| !p.conversations.is_empty()),
            of(&|p| p.account.sessions == Sessions::Claude),
        )
    }

    /// `trial` with `program`, started with `words` and the variable of its home set to `home`,
    /// a path in the scratch.
    fn trial_with(
        program: &Program,
        words: &str,
        home: Option<&str>,
    ) -> (tempfile::TempDir, Stage) {
        let dir = short_dir();
        let scratch = dir.path().to_path_buf();
        let at = home.map(|h| scratch.join(h).display().to_string());
        let mut env = vec![("AGENT_FLEET_JOB", ME)];
        if let Some(at) = &at {
            env.push((program.start.home.unwrap().0, at));
        }
        let s = stage_of(program.process, words, Some(scratch), true, false, &env);
        (dir, s)
    }

    /// Only one program writes down which conversation it has. Of any other it is not known,
    /// unless no agent here has one of that program.
    #[test]
    fn a_trial_whose_conversation_cannot_be_told_is_refused() {
        if !has_tmux() {
            return;
        }
        let (program, recorded) = programs();
        let none = State::default();
        // A helper of the program goes the same way.
        for words in ["", "app-server"] {
            let (_dir, s) = trial_with(program, words, None);
            let asks = |state: &State, taken: &[(&str, &str)]| asks_of(&s, state, taken, NO_RECORD);
            let why = asks(&none, &[("one", program.kind)]);
            assert!(why.contains("cannot be told"), "{words}: {why}");
            // How its maker ends it: the look comes before the command.
            let look = why.find("First look which conversation runs in its pane");
            let socket = real(s.socket.to_str().unwrap());
            let end = why.find(&format!("`tmux -S {socket} kill-server`"));
            assert_eq!(why.matches("kill-server").count(), 1, "{why}");
            assert!(why.contains("only as the one who started"), "{why}");
            assert!(look.is_some() && look < end, "{why}");
            assert!(why.contains("none of the fleet's"), "{why}");

            assert_eq!(asks(&none, &[("one", recorded.kind)]), "", "{words}");
            let why = asks(&none, &[("one", "no-such-program")]);
            assert!(why.contains("cannot be told"), "an unknown kind: {why}");

            // An agent whose conversation the host has not written down.
            let up = |host: &str| {
                let agent = serde_json::json!({ "host": host, "kind": program.kind,
                    "state": "working", "since": "2026-01-01T00:00:00Z" });
                let mut state = State::default();
                let agent = serde_json::from_value(agent).unwrap();
                state.agents.insert("agent:h/s/other".into(), agent);
                state
            };
            let why = asks(&up("h"), &[("one", recorded.kind)]);
            assert!(why.contains("cannot be told"), "{words}: {why}");
            assert_eq!(asks(&up("elsewhere"), &[("one", recorded.kind)]), "");
        }
        let (_dir, s) = trial_with(program, "resume held-one", None);
        let unread = not_the_fleets(u32::MAX, program, &owner(&s, &none), &BTreeMap::new(), "");
        assert!(unread.unwrap_err().contains("environment cannot be read"));
        let why = asks_of(&s, &none, &[("held-one", program.kind)], NO_RECORD);
        assert!(why.contains("has that conversation"), "{why}");
        assert!(!why.contains("kill-server"), "{why}");
    }

    /// A home in the scratch counts when all of its conversations are there too.
    #[test]
    fn a_home_in_the_scratch_proves_a_trial_only_with_its_conversations() {
        use std::os::unix::fs::symlink;
        if !has_tmux() {
            return;
        }
        let (program, _) = programs();
        let none = State::default();
        let taken = [("held-one", program.kind)];
        let theirs = tempfile::tempdir().unwrap();
        std::fs::write(theirs.path().join("theirs.jsonl"), "").unwrap();

        let (_dir, s) = trial_with(program, "", Some("home"));
        let asks = || asks_of(&s, &none, &taken, NO_RECORD);
        let home = s.scratch.join("home");
        let why = asks();
        assert!(why.contains("cannot be told"), "no such home: {why}");
        std::fs::create_dir(&home).unwrap();
        assert_eq!(asks(), "", "no conversation yet");
        for folder in program.conversations {
            let folder = home.join(folder);
            for to in [theirs.path(), std::path::Path::new("/nonexistent-folder")] {
                symlink(to, &folder).unwrap();
                let why = asks();
                assert!(why.contains("cannot be told"), "{}: {why}", to.display());
                std::fs::remove_file(&folder).unwrap();
            }
            let day = folder.join("2026/12");
            std::fs::create_dir_all(&day).unwrap();
            std::fs::write(day.join("log-own.jsonl"), "").unwrap();
            symlink(&day, folder.join("again")).unwrap();
            assert_eq!(asks(), "", "its own");
            let link = day.join("linked.jsonl");
            symlink(theirs.path().join("theirs.jsonl"), &link).unwrap();
            let why = asks();
            assert!(why.contains("cannot be told"), "one of them: {why}");
            std::fs::remove_file(&link).unwrap();
            // A copy of a home brings the fleet's conversations with it.
            let copy = day.join("log-held-one.jsonl");
            std::fs::write(&copy, "").unwrap();
            let why = asks();
            assert!(why.contains("has that conversation"), "{why}");
            assert!(!why.contains("kill-server"), "{why}");
            std::fs::remove_file(&copy).unwrap();
        }
        // A record under its pid counts for any program, whatever its home says.
        let why = asks_of(&s, &none, &taken, |_| Ok(Some("held-one".into())));
        assert!(why.contains("has that conversation"), "{why}");
        let why = asks_of(&s, &none, &taken, |_| {
            Err("its session record is torn".into())
        });
        assert!(why.contains("record is torn"), "{why}");
        std::fs::rename(&home, s.scratch.join("its-own")).unwrap();
        symlink(theirs.path(), &home).unwrap();
        let why = asks();
        assert!(why.contains("cannot be told"), "a linked home: {why}");
    }

    /// An agent of the program ran here once. A trial on the person's own home is refused with the
    /// way its maker has; one with a home made for it is ended as before.
    #[tokio::test]
    async fn a_trial_needs_a_home_made_for_it_once_the_program_ran_here() {
        if !has_tmux() {
            return;
        }
        let (program, _) = programs();
        let state = State::default();
        let taken = [("held-one", program.kind)];
        let persons = tempfile::tempdir().unwrap();
        for home in [None, Some(persons.path().to_str().unwrap())] {
            let (_dir, s) = trial_with(program, "", home);
            let why = asks_of(&s, &state, &taken, NO_RECORD);
            assert!(why.contains("cannot be told"), "{home:?}: {why}");
            let socket = real(s.socket.to_str().unwrap());
            assert!(
                why.contains(&format!("tmux -S {socket} kill-server")),
                "{why}"
            );
            assert!(why.ends_with("ask your lead"), "{why}");
        }

        let (_dir, s) = trial_with(program, "", Some("home"));
        std::fs::create_dir(s.scratch.join("home")).unwrap();
        let data = tempfile::tempdir().unwrap();
        save(data.path(), &taken);
        let owner = owner(&s, &state).trial(Trial {
            caller: std::process::id(),
            data: data.path().to_path_buf(),
            session_of: NO_RECORD,
        });
        let names = crate::kill::names().unwrap();
        let named = |p: u32| crate::kill::is_agent_program(&names, p);
        let tree = holding(&Procs::read(), s.stand_in, &owner, &named).expect("proven");
        assert!(tree.trial);
        let note = end(&tree, &owner, &named, Duration::from_secs(5)).await;
        assert!(note[0].starts_with("ended"), "{note:?}");
    }
}
