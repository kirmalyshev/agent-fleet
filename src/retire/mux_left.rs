//! #2567: a tmux server a retired agent left in its scratch, with what its panes run.
//!
//! `scan::fleet_pids` spares every multiplexer by its name, so that a person's own is never
//! signalled. This is the one way past that, and it is narrow: the server's own socket and
//! folder lie in the scratch of an agent the hub's record says is retired, nobody is attached,
//! and every process under it is a waiting shell or a program of that scratch. Any doubt and
//! any failed read keeps the whole server, which is then named, not ended.

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::{Arc, LazyLock, Mutex};

use chrono::Utc;

use crate::agent_id::short;
use crate::kill::ScratchDir;
use crate::platform::Proc;
use crate::scan::{Leftover, Procs, inside};
use crate::state::State;

/// What the proof reads of a process beside the table. A test gives its own.
pub(crate) struct Look<'a> {
    pub argv: &'a (dyn Fn(u32) -> Vec<String> + Send + Sync),
    pub environ: &'a (dyn Fn(u32) -> Option<Vec<u8>> + Send + Sync),
    /// The kernel's program file, as the scratch rule asks it.
    pub exe: &'a (dyn Fn(u32) -> Option<(String, bool)> + Send + Sync),
    pub owner: &'a (dyn Fn(u32) -> Option<u32> + Send + Sync),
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

/// The script a shell runs, when it is `argv[1]` as it stands: an option there, a relative path
/// or another interpreter proves nothing. `argv` is what the process says of itself, so this
/// proves less than the kernel's program file.
fn shell_script(argv: &[String]) -> Option<&str> {
    let [shell, script, ..] = argv else {
        return None;
    };
    let name = shell.trim_start_matches('-').rsplit('/').next()?;
    (crate::sweep::SHELLS.contains(&name) && Path::new(script).is_absolute())
        .then_some(script.as_str())
}

/// The environment of `pid` if it may be stopped at all: the user's own, identified, read,
/// not kept, and not marked another live agent's.
fn stoppable(
    pid: u32,
    p: &Proc,
    agent: &str,
    live: &HashSet<String>,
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
    let mark = crate::scan::marks_of_env(&env).agent;
    if mark.is_some_and(|a| a != agent && live.contains(&a)) {
        return Err(format!("pid {pid} is a live agent's"));
    }
    Ok(env)
}

/// Every part of the server `server` in `agent`'s scratch `dir` proved, or the first that is not.
fn prove(
    procs: &Procs,
    server: u32,
    dir: &ScratchDir,
    agent: &str,
    live: &HashSet<String>,
    kept: &dyn Fn(u32) -> bool,
    look: &Look<'_>,
) -> Result<Vec<Leftover>, String> {
    let p = procs.0.get(&server).ok_or("it is gone")?;
    if !p.cwd.as_deref().is_some_and(|c| inside(c, &dir.real)) {
        return Err("its folder is not in the scratch".into());
    }
    let env = stoppable(server, p, agent, live, kept, look)?;
    let own = socket(&(look.argv)(server), &env, look.uid).ok_or("its socket cannot be told")?;
    let Some(own) = dir.place(&own) else {
        return Err("its socket is outside the scratch".into());
    };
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
        if theirs == own || dir.place(&theirs).as_ref() == Some(&own) {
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
            stoppable(pid, c, agent, live, kept, look)?;
            let ours = crate::sweep::bare_shell(c)
                || (look.exe)(pid).is_some_and(|(x, _)| inside(&x, &dir.real))
                || shell_script(&(look.argv)(pid)).is_some_and(|s| dir.place(s).is_some());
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

/// The agents of this host and session, retired by the hub's record and with none of their
/// name up, that have a tmux server standing in their scratch under `base`.
fn servers(state: &State, prefix: &str, base: &str, procs: &Procs) -> Vec<(u32, String)> {
    let mut out = Vec::new();
    for (&pid, p) in &procs.0 {
        // A server has panes; a client has nothing under it.
        if !tmux_named(p)
            || !crate::scan::reparented(procs, pid)
            || !procs.0.values().any(|c| c.ppid == pid)
        {
            continue;
        }
        let rest = p
            .cwd
            .as_deref()
            .and_then(|c| c.strip_prefix(base)?.strip_prefix('/'));
        let mut parts = rest.unwrap_or_default().split('/');
        let (Some(session), Some(name)) = (parts.next(), parts.next()) else {
            continue;
        };
        let Some(host) = crate::agent_id::agent_host(prefix) else {
            continue;
        };
        let agent = format!("agent:{host}/{session}/{name}");
        let named = state.renamed.get(&agent).unwrap_or(&agent);
        if agent.starts_with(prefix)
            && (state.retire_removed(&agent) || state.retire_removed(named))
            && !state.agents.keys().any(|a| short(a) == name || a == named)
        {
            out.push((pid, agent));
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
    let mut out = Vec::new();
    for (server, agent) in servers(state, &fleet.prefix, &base_real, procs) {
        let kept =
            |pid| crate::scan::keep_covers_for_automation(state, procs, host, pid, Utc::now());
        let proved = match ScratchDir::of(base, &agent) {
            Some(dir) => prove(procs, server, &dir, &agent, &fleet.live, &kept, look),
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
