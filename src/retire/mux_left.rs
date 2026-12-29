//! #2567: a tmux server a retired agent left in its scratch, with what its panes run.
//!
//! A server is found by the folder it stands in. One that stands at `/` is found by its socket,
//! and then also has to have started within that agent's life, to see the file system the host
//! sees, and its agent's scratch folder has to be gone, with no held copy of it.
//! `scan::fleet_pids` spares every multiplexer by its name, so that a person's own is never
//! signalled. This is the one way past that, and it is narrow: the server stands in the scratch
//! of an agent the hub's record says is retired, the kernel says the socket it listens on lies
//! there and nobody is connected to it, and every process under it is a waiting shell or a
//! program of that scratch. Any doubt and any failed read keeps the whole server, which is then
//! named, not ended. Where the kernel does not tell sockets (macOS), every such server stays.

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::{Arc, LazyLock, Mutex};

use chrono::{DateTime, TimeDelta, Utc};

use crate::agent_id::short;
use crate::kill::ScratchDir;
use crate::platform::{Listening, Proc};
use crate::scan::{Attrib, Leftover, Marks, Procs, inside, mark_owner, marks_of_env};
use crate::state::State;

/// What the proof reads of a process beside the table. A test gives its own.
pub(crate) struct Look<'a> {
    pub argv: &'a (dyn Fn(u32) -> Vec<String> + Send + Sync),
    pub environ: &'a (dyn Fn(u32) -> Option<Vec<u8>> + Send + Sync),
    /// The kernel's program file, as the scratch rule asks it.
    pub exe: &'a (dyn Fn(u32) -> Option<(String, bool)> + Send + Sync),
    pub owner: &'a (dyn Fn(u32) -> Option<u32> + Send + Sync),
    pub listening: &'a (dyn Fn(u32) -> Option<Vec<Listening>> + Send + Sync),
    /// `platform::mount_namespace`.
    pub mounts: &'a (dyn Fn(u32) -> Option<String> + Send + Sync),
    pub uid: u32,
}

fn argv(pid: u32) -> Vec<String> {
    crate::scan::argvs_of(&[pid])
        .into_iter()
        .next()
        .map(|(_, a)| a)
        .unwrap_or_default()
}

fn look() -> Look<'static> {
    Look {
        argv: &argv,
        environ: &crate::platform::environ,
        exe: &crate::scan::exe_of,
        owner: &crate::platform::owner,
        listening: &crate::platform::listening,
        mounts: &crate::platform::mount_namespace,
        // SAFETY: getuid has no precondition and cannot fail.
        uid: unsafe { libc::getuid() },
    }
}

/// What becomes of one server.
#[derive(Debug)]
pub(crate) enum Verdict {
    /// The server and all under it, each proved.
    Ended(Vec<Leftover>),
    /// Why it stays.
    Kept(String),
}

fn tmux_named(p: &Proc) -> bool {
    p.name.split(':').next() == Some("tmux")
}

fn var(env: &[u8], key: &str) -> Option<String> {
    env.split(|&b| b == 0)
        .filter_map(|e| std::str::from_utf8(e).ok())
        .find_map(|e| e.strip_prefix(key)?.strip_prefix('=').map(str::to_string))
}

/// The socket a tmux process with `argv` and `env` talks on. `None`: it cannot be told.
fn socket(argv: &[String], env: &[u8], uid: u32) -> Option<String> {
    // A title written over the arguments says nothing about the flags.
    if Path::new(argv.first()?).file_name()? != "tmux" {
        return None;
    }
    let (mut path, mut label) = (None, None);
    let mut words = argv[1..].iter();
    while let Some(word) = words.next() {
        let Some(flags) = word.strip_prefix('-').filter(|f| !f.is_empty()) else {
            break;
        };
        let flag = flags.chars().next()?;
        let joined = &flags[flag.len_utf8()..];
        if "SLfcT".contains(flag) {
            let value = match joined {
                "" => words.next()?.clone(),
                joined => joined.to_string(),
            };
            match flag {
                'S' => path = Some(value),
                'L' => label = Some(value),
                _ => {}
            }
        } else if !flags.chars().all(|c| "2CDluvNhV".contains(c)) {
            return None;
        }
    }
    let path = match (path, label) {
        (Some(path), _) => path,
        (None, None) if var(env, "TMUX").is_some() => var(env, "TMUX")?.split(',').next()?.into(),
        (None, label) => {
            let dir = var(env, "TMUX_TMPDIR").filter(|d| !d.is_empty());
            let dir = dir.as_deref().unwrap_or("/tmp");
            format!("{dir}/tmux-{uid}/{}", label.as_deref().unwrap_or("default"))
        }
    };
    Path::new(&path).is_absolute().then_some(path)
}

/// The script a shell runs: the kernel says the program is a listed shell, and `argv[1]` is the
/// script as it stands. An option there, a relative path or a deleted program proves nothing.
/// `argv` is what the process says of itself, so the script is proved less well than the shell.
fn shell_script(exe: Option<(String, bool)>, argv: &[String]) -> Option<&str> {
    let (exe, deleted) = exe?;
    let name = Path::new(&exe).file_name()?.to_str()?;
    let script = argv.get(1)?;
    (!deleted && crate::sweep::SHELLS.contains(&name) && Path::new(script).is_absolute())
        .then_some(script.as_str())
}

/// The environment of `pid` if it may be stopped at all: the user's own, identified, read,
/// not kept, and claimed by no live agent.
fn stoppable(
    pid: u32,
    p: &Proc,
    claimed: &dyn Fn(u32, &Proc, &[u8]) -> bool,
    kept: &dyn Fn(u32) -> bool,
    look: &Look<'_>,
) -> Result<Vec<u8>, String> {
    if (look.owner)(pid) != Some(look.uid) {
        return Err(format!("pid {pid} is not proved this user's"));
    }
    if p.started.is_none() {
        return Err(format!("pid {pid} has no start time"));
    }
    let Some(env) = (look.environ)(pid) else {
        return Err(format!("the environment of pid {pid} cannot be read"));
    };
    if kept(pid) || p.service.is_some() {
        return Err(format!("pid {pid} is kept"));
    }
    if claimed(pid, p, &env) {
        return Err(format!("pid {pid} is a live agent's"));
    }
    Ok(env)
}

/// Where a server was found.
enum Stands {
    InScratch,
    /// At `/`, found by its socket: the lives of the agent the record can bound, each from
    /// `agent.up` to the retire that removed it.
    AtRoot(Vec<(DateTime<Utc>, DateTime<Utc>)>),
}

fn lives(state: &State, agent: &str) -> Vec<(DateTime<Utc>, DateTime<Utc>)> {
    let named = state.renamed.get(agent).map_or(agent, String::as_str);
    state
        .retires_of(agent)
        .chain(
            (named != agent)
                .then(|| state.retires_of(named))
                .into_iter()
                .flatten(),
        )
        .filter_map(|r| {
            let up = ulid::Ulid::from_string(r.removed_life()?).ok()?;
            Some((up.datetime().into(), r.since))
        })
        .collect()
}

/// Neither `dir`, `<base>/<session>/<name>`, nor a copy of it moved aside stands. Only "not
/// found" says so: whatever else cannot be told reads as standing.
fn gone(dir: &str) -> Result<(), String> {
    use std::io::ErrorKind::NotFound;
    let dir = Path::new(dir);
    match std::fs::symlink_metadata(dir) {
        Err(e) if e.kind() == NotFound => {}
        Ok(_) => return Err("its agent's scratch folder still stands".into()),
        Err(e) => return Err(format!("its agent's scratch folder cannot be read: {e}")),
    }
    let parts = || {
        let session = dir.parent()?;
        Some((
            session.parent()?,
            session.file_name()?,
            dir.file_name()?.to_str()?,
        ))
    };
    let (base, session, name) = parts().ok_or("its agent's scratch folder has no parent")?;
    let held = base.join(crate::tmpdir::repos::HELD).join(session);
    let unread = |e: std::io::Error| format!("the held copies cannot be listed: {e}");
    let list = match std::fs::read_dir(held) {
        Ok(list) => list,
        Err(e) if e.kind() == NotFound => return Ok(()),
        Err(e) => return Err(unread(e)),
    };
    // `<name>@<seconds>`, and the notes beside it, `.from` and `.stays`.
    for entry in list {
        let entry = entry.map_err(unread)?.file_name();
        if entry.to_string_lossy().split('@').next() == Some(name) {
            return Err("a held copy of its agent's scratch folder stands".into());
        }
    }
    Ok(())
}

/// What a server at `/` has to show beside the rest: it is the agent's own by when it started,
/// its socket's path means what it means here, and nothing is left of the folder it was in.
fn at_root(
    server: u32,
    p: &Proc,
    lives: &[(DateTime<Utc>, DateTime<Utc>)],
    dir: &ScratchDir,
    look: &Look<'_>,
) -> Result<(), String> {
    let started = p.started.ok_or("its start time is not known")?;
    // A start time is told to the second.
    let within = |(up, gone): &(DateTime<Utc>, DateTime<Utc>)| {
        started >= *up && started + TimeDelta::seconds(1) <= *gone
    };
    if !lives.iter().any(within) {
        return Err("it is not shown to have started within that agent's life".into());
    }
    // A container on the same network can have bound the same text.
    let own = (look.mounts)(std::process::id());
    if own.is_none() || (look.mounts)(server) != own {
        return Err("it is not shown to see the file system this host sees".into());
    }
    gone(&dir.real)
}

/// Every part of the server `server` in `agent`'s scratch `dir` proved, or the first that is not.
fn prove(
    procs: &Procs,
    server: u32,
    dir: &ScratchDir,
    stands: &Stands,
    claimed: &dyn Fn(u32, &Proc, &[u8]) -> bool,
    kept: &dyn Fn(u32) -> bool,
    look: &Look<'_>,
) -> Result<Vec<Leftover>, String> {
    let p = procs.0.get(&server).ok_or("it is gone")?;
    let there = |c: &str| match stands {
        Stands::InScratch => inside(c, &dir.real),
        Stands::AtRoot(_) => c == "/",
    };
    if !p.cwd.as_deref().is_some_and(there) {
        return Err("its folder is not in the scratch".into());
    }
    // The kernel's word for the socket: what the arguments and environment give is where tmux
    // was asked to listen, not where it does.
    let sockets = (look.listening)(server).ok_or("this system does not tell its socket")?;
    if sockets.is_empty() {
        return Err("it listens on no socket that can be seen".into());
    }
    let mut own = Vec::new();
    for s in &sockets {
        own.push(
            dir.place(&s.path)
                .ok_or("its socket is outside the scratch")?,
        );
        if s.connected > 0 {
            return Err("somebody is connected to its socket".into());
        }
    }
    if let Stands::AtRoot(lives) = stands {
        at_root(server, p, lives, dir, look)?;
    }
    stoppable(server, p, claimed, kept, look)?;
    let under: HashSet<u32> = procs.tree(server).into_iter().collect();
    // A client that joined before the folder went stays connected, so the table is asked.
    for (&pid, c) in &procs.0 {
        if under.contains(&pid) || c.zombie || !tmux_named(c) {
            continue;
        }
        let owner = (look.owner)(pid);
        if owner.is_some_and(|u| u != look.uid) {
            continue;
        }
        let theirs = (look.environ)(pid).and_then(|env| socket(&(look.argv)(pid), &env, look.uid));
        let Some(theirs) = theirs else {
            return Err(format!("the socket of tmux pid {pid} cannot be told"));
        };
        if own.contains(&dir.place(&theirs).unwrap_or(theirs)) {
            return Err(format!("tmux pid {pid} is on its socket"));
        }
    }
    let mut them = Vec::new();
    for &pid in &under {
        let c = procs.0.get(&pid).ok_or("a process under it is gone")?;
        if c.zombie {
            continue;
        }
        if pid != server {
            stoppable(pid, c, claimed, kept, look)?;
            let ours = crate::sweep::bare_shell(c)
                || (look.exe)(pid).is_some_and(|(x, _)| inside(&x, &dir.real))
                || shell_script((look.exe)(pid), &(look.argv)(pid))
                    .is_some_and(|s| dir.place(s).is_some());
            if !ours {
                return Err(format!(
                    "pid {pid} in a pane is neither a waiting shell nor a program of the scratch"
                ));
            }
        }
        them.push(Leftover {
            pid,
            started: c.started,
            command: c.args.clone().unwrap_or_else(|| c.name.clone()),
        });
    }
    Ok(them)
}

/// Whether the record says `agent`'s removal was asked after `started`, when its server did:
/// the record of an earlier life of the name says nothing of a later one's server (#2851).
fn removed_since(state: &State, agent: &str, started: Option<DateTime<Utc>>) -> bool {
    // A start time is told to the second.
    started.is_some_and(|at| {
        state
            .retires_of(agent)
            .any(|r| r.removed() && at + TimeDelta::seconds(1) <= r.since)
    })
}

/// The tmux servers of an agent of this host and session with none of its name up: those standing
/// in its scratch under a `base`, and those at `/` whose socket is in it. With each, whether the
/// hub's record says a retire removed the agent, and whether it stands at `/`.
fn servers(
    state: &State,
    prefix: &str,
    base: &[&str],
    procs: &Procs,
    look: &Look<'_>,
) -> Vec<(u32, String, bool, bool)> {
    let mut out = Vec::new();
    for (&pid, p) in &procs.0 {
        // A server has panes; a client has nothing under it.
        if !tmux_named(p)
            || !crate::scan::reparented(procs, pid)
            || !procs.0.values().any(|c| c.ppid == pid)
        {
            continue;
        }
        let under = |path: &str| {
            base.iter()
                .find_map(|b| Some(path.strip_prefix(b)?.strip_prefix('/')?.to_string()))
        };
        let at_root = p.cwd.as_deref() == Some("/");
        let rest = match at_root {
            true => (look.listening)(pid).and_then(|s| under(&s.first()?.path)),
            false => p.cwd.as_deref().and_then(under),
        };
        let rest = rest.unwrap_or_default();
        let mut parts = rest.split('/');
        let (Some(session), Some(name)) = (parts.next(), parts.next()) else {
            continue;
        };
        let Some(host) = crate::agent_id::agent_host(prefix) else {
            continue;
        };
        let agent = format!("agent:{host}/{session}/{name}");
        let named = state.renamed.get(&agent).unwrap_or(&agent);
        if agent.starts_with(prefix) && !state.agents.keys().any(|a| short(a) == name || a == named)
        {
            let due_back = state.agents.returning(&agent) || state.agents.returning(named);
            let retired = !due_back
                && (removed_since(state, &agent, p.started)
                    || removed_since(state, named, p.started));
            out.push((pid, agent, retired, at_root));
        }
    }
    out
}

/// What the host does with each server this pass.
fn judge(
    state: &State,
    host: &str,
    session: &str,
    base: &Path,
    procs: &Procs,
    look: &Look<'_>,
) -> Vec<(u32, String, Verdict)> {
    let fleet = crate::scan::Fleet::of(state, host, session, &[]);
    let base_real = crate::scan::real(&base.to_string_lossy());
    let trees = state
        .assigned_worktree_details(host)
        .into_iter()
        .filter(|a| !a.in_place && fleet.live.contains(a.agent.as_str()))
        .filter_map(|a| {
            Some((
                crate::scan::real(a.worktree.as_deref()?),
                a.agent.to_string(),
            ))
        })
        .collect();
    let marks = |pid| (look.environ)(pid).map(|e| marks_of_env(&e));
    let attrib = Attrib::of(state, host, procs, trees, marks);
    // Everything that spares a process elsewhere: the broad owner, the pane mark by itself (a
    // job mark hides it there), and a detached job's record, its leader alive or not.
    let claimed = |pid: u32, p: &Proc, env: &[u8]| {
        let up = |a: &String| fleet.live.contains(a);
        let pane = Marks {
            agent: None,
            pane: marks_of_env(env).pane,
        };
        attrib.owner(procs, pid).as_ref().is_some_and(up)
            || mark_owner(&pane, &attrib.panes, &attrib.spawned, p.started)
                .as_ref()
                .is_some_and(up)
            || state
                .detached
                .values()
                .any(|d| d.host == host && up(&d.agent) && (d.pid == pid || p.pgid == Some(d.pid)))
    };
    let kept = |pid| crate::scan::keep_covers_for_automation(state, procs, host, pid, Utc::now());
    let mut out = Vec::new();
    let given = base.to_string_lossy();
    let bases = [base_real.as_str(), &given];
    for (server, agent, retired, root) in servers(state, &fleet.prefix, &bases, procs, look) {
        let proved = match ScratchDir::of(base, &agent) {
            // The hub drops a retire `SPAWN_KEPT` after its request: from then on, said only.
            _ if !retired => Err(
                "the hub's state holds no retire of it since the server started, or it is due \
                 back"
                    .into(),
            ),
            Some(dir) => {
                let stands = match root {
                    true => Stands::AtRoot(lives(state, &agent)),
                    false => Stands::InScratch,
                };
                prove(procs, server, &dir, &stands, &claimed, &kept, look)
            }
            None => Err("the scratch folder's own path cannot be proved".into()),
        };
        let verdict = proved.map_or_else(Verdict::Kept, Verdict::Ended);
        out.push((server, agent, verdict));
    }
    out
}

/// Each server is named once for each thing there is to say of it.
static SAID: LazyLock<Mutex<HashMap<u32, String>>> = LazyLock::new(Default::default);

fn say(server: u32, line: String) {
    let mut said = SAID.lock().unwrap_or_else(|e| e.into_inner());
    if said.get(&server) != Some(&line) {
        eprintln!("agent-fleet host: {line}");
        said.insert(server, line);
    }
}

/// One pass: ends what is proved and names what stays.
pub(crate) async fn stop(
    view: Arc<crate::host::View>,
    host: &str,
    session: &str,
    base: &Path,
    procs: &Procs,
) {
    for (server, agent, verdict) in judge(&view.state, host, session, base, procs, &look()) {
        let them = match verdict {
            Verdict::Kept(why) => {
                say(
                    server,
                    format!("tmux server pid {server} of {agent} kept: {why}"),
                );
                continue;
            }
            Verdict::Ended(them) => them,
        };
        // Proved again on the table of each signal, as long as the server stands.
        let protected = |now: &Procs, pid: u32| {
            if crate::scan::keep_covers_for_automation(&view.state, now, host, pid, Utc::now()) {
                return true;
            }
            now.0.get(&server).is_some_and(|p| !p.zombie)
                && !judge(&view.state, host, session, base, now, &look())
                    .iter()
                    .any(|(s, _, v)| *s == server && matches!(v, Verdict::Ended(_)))
        };
        let how = crate::scan::stop_left_mux(&them, crate::scan::GRACE, &protected).await;
        let how = how.unwrap_or_else(|e| e);
        say(
            server,
            format!("tmux server pid {server} of {agent}: {how}"),
        );
    }
}

#[cfg(test)]
#[path = "mux_left/tests.rs"]
mod tests;
