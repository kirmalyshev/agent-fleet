//! `agent-fleet kill`: the process table it judges and its kill policy. `hook bash` is in
//! `kill/hook.rs`, the timed runner `limited` in `kill/limited.rs`. A process is killed only when
//! it is the caller's own, an orphan doctor proved, or a process the watch reported hung and
//! `kill`'s own sample finds idle; never an agent, a multiplexer pane, a registered instance's
//! daemons, or anything above one of them. A provable test daemon (`test_daemon`: an
//! `agent-fleet hub`/`host` on an instance and data dir no registered instance owns) loses the
//! daemon refusal and is judged like anything else.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};

#[cfg(target_os = "linux")]
mod hidden;
mod hook;
mod limited;
mod mux_stop;
mod queue;
mod wide;

#[cfg(target_os = "linux")]
pub(crate) use hidden::{hides, own_hidden_host};
pub(crate) use hook::{
    AGY_UNKNOWN_CALL, GROK_UNKNOWN_CALL, agy_deny, checkout_guard, from_agy, from_grok, herdr_hook,
    hook, pane_refusal, pane_refused, refuse_after, session_socket,
};
pub(crate) use limited::{
    TimedOut, limited, limited_cap, limited_fed, limited_filed, limited_in_group, limited_sync,
};
pub(crate) use queue::heavy_guard;
pub(crate) use wide::{marked as wide_marked, refusal as wide_refusal};

#[derive(Debug, Clone)]
pub struct Proc {
    pub ppid: u32,
    pub name: String,
    /// Its argv, space-joined, where it was read: `table` reads it for `agent-fleet` processes
    /// only, which `stray_host` needs.
    pub args: Option<String>,
    /// The service manager unit that owns it (`table` fills it): never killable.
    pub service: Option<String>,
}

/// The subcommand of an `agent-fleet` argv (`agent-fleet --as X host …` → `host`): the first
/// word after the binary that is no flag. Every global flag takes a value.
pub fn fleet_subcommand(args: &str) -> Option<&str> {
    let mut words = args.split_whitespace().skip(1);
    loop {
        match words.next() {
            Some(f) if f.starts_with('-') => {
                if !f.contains('=') {
                    words.next();
                }
            }
            other => return other,
        }
    }
}

/// An `agent-fleet host` that is not this machine's host: one run from a cargo `target/` build
/// (`target/debug/agent-fleet host …`, an agent's throwaway test host), or one inside an agent's
/// process tree. This machine's host is the installed binary, started by its service manager
/// outside every agent; a test host's `timeout` wrapper is reparented to init once the agent's
/// shell exits, so the build path is what still tells them apart (#302). It may deliver real
/// tells into live panes, so it is a stray `agent-fleet kill` accepts; every other
/// `agent-fleet` process, and one whose argv is unread, is protected.
pub fn stray_host(t: &Table, pid: u32) -> bool {
    let Some(args) = t
        .get(&pid)
        .filter(|p| p.name == "agent-fleet")
        .and_then(|p| p.args.as_deref())
    else {
        return false;
    };
    let built = args
        .split_whitespace()
        .next()
        .is_some_and(|bin| bin.contains("target/debug/") || bin.contains("target/release/"));
    fleet_subcommand(args) == Some("host") && (built || agent_of(t, pid).is_some())
}

/// `flag`'s value in a space-joined `args` (`--flag v` or `--flag=v`; the last wins). Values
/// are positional: a `--flag` followed by nothing or by another flag reads it as the value —
/// the data-dir check in `test_daemon` bounds what a misread name can prove.
fn flag_value<'a>(args: &'a str, flag: &str) -> Option<&'a str> {
    let mut out = None;
    let mut words = args.split_whitespace().skip(1);
    while let Some(w) = words.next() {
        if w == flag {
            out = words.next().or(out);
        } else if let Some(v) = w.strip_prefix(flag).and_then(|r| r.strip_prefix('=')) {
            out = Some(v);
        }
    }
    out
}

/// The directories a throwaway data root provably lives under: the fixed temp roots
/// (resolved — callers compare against resolved paths). The caller's `$TMPDIR` counts only
/// when it is itself disposable space — strictly inside a fixed root or the fleet's per-agent
/// scratch root (`tmpdir`), never a bare `/`, a dir elsewhere in `HOME` (which may hold the
/// platform data dir) or a shared dir a stray `TMPDIR=/srv` would smuggle in. Callers add the
/// trees they hold: a daemon's data dir inside a worktree the caller owns is as disposable as
/// the tree itself.
pub fn temp_roots() -> Vec<String> {
    temp_roots_in(
        &std::env::temp_dir(),
        crate::tmpdir::cache_base().as_deref(),
    )
}

/// The fleet scratch dirs of `agents` under the scratch root `base` (`tmpdir::dir_in`),
/// resolved: an agent's own disposable space, which the sweep deletes once it is retired, so a
/// daemon's data dir there is as throwaway as one in its worktree (#891).
pub fn scratch_grounds<'a>(
    base: Option<&Path>,
    agents: impl IntoIterator<Item = &'a str>,
) -> Vec<String> {
    let Some(base) = base else {
        return Vec::new();
    };
    agents
        .into_iter()
        .filter_map(|a| crate::tmpdir::dir_in(base, a))
        .map(|d| crate::scan::real(&d.to_string_lossy()))
        .collect()
}

/// The scratch dir of `agent` alone, on positive proof (#1440): `base/<session>/<name>` with
/// `base` resolved. `None` when anything below `base` is a link, which would make another
/// folder's processes the agent's.
pub fn scratch_ground(base: &Path, agent: &str) -> Option<String> {
    let base = crate::scan::real(&base.to_string_lossy());
    let dir = crate::tmpdir::dir_in(Path::new(&base), agent)?;
    let dir = dir.to_str()?;
    (crate::scan::real(dir) == dir).then(|| dir.to_string())
}

/// `scratch_ground` with the spelling its agent was given, which differs where the cache folder
/// lies behind a symlink (#2456). Both are taken from the root before the folder is deleted.
pub struct ScratchDir {
    /// As the agent's `TMPDIR` names it.
    given: String,
    pub real: String,
}

impl ScratchDir {
    pub fn of(base: &Path, agent: &str) -> Option<Self> {
        let real = scratch_ground(base, agent)?;
        let given = crate::tmpdir::dir_in(base, agent)?.to_str()?.to_string();
        Some(Self { given, real })
    }

    /// Where `path` lies in the folder, as its resolved name: `path` is the folder or under it,
    /// by whole parts, in one of the two spellings. What is still on disk can only refuse: a
    /// link that leads out by now, or nowhere, proves nothing.
    pub fn place(&self, path: &str) -> Option<String> {
        let at = Path::new(path);
        let rest = self.rest(at)?;
        // The deepest part that is there, a link included, says where the path leads.
        let there = at.ancestors().find(|a| a.symlink_metadata().is_ok())?;
        let led = std::fs::canonicalize(there).ok()?;
        let led = Path::new(&crate::scan::real(&led.to_string_lossy()))
            .join(at.strip_prefix(there).ok()?);
        if !led.starts_with(&self.real) {
            return None;
        }
        // Never `join("")`: it ends in a slash, which `scan::inside` would not match.
        let mut out = PathBuf::from(&self.real);
        if !rest.as_os_str().is_empty() {
            out.push(rest);
        }
        Some(out.to_string_lossy().into_owned())
    }

    /// What follows the folder in `path`, in either spelling, with no `..` in it.
    fn rest<'a>(&self, path: &'a Path) -> Option<&'a Path> {
        let rest = path
            .strip_prefix(&self.given)
            .or_else(|_| path.strip_prefix(&self.real))
            .ok()?;
        rest.components()
            .all(|c| matches!(c, std::path::Component::Normal(_)))
            .then_some(rest)
    }

    /// `scan::real` for `test_daemon_by`: a path in neither spelling as ever, one in them only
    /// as `place` proves it, else empty, which lies in no folder.
    pub fn resolve(&self, path: &str) -> String {
        match self.rest(Path::new(path)) {
            Some(_) => self.place(path).unwrap_or_default(),
            None => crate::scan::real(path),
        }
    }
}

/// `temp_roots` for a given `$TMPDIR` and scratch root.
fn temp_roots_in(tmp: &Path, scratch: Option<&Path>) -> Vec<String> {
    let real = |p: &Path| crate::scan::real(&p.to_string_lossy());
    let mut out: Vec<String> = ["/tmp", "/var/tmp", "/var/folders"]
        .into_iter()
        .map(|p| real(Path::new(p)))
        .collect();
    let tmp = real(tmp);
    let under = |root: &str| tmp != root && crate::scan::inside(&tmp, root);
    if out.iter().any(|r| under(r)) || scratch.map(real).is_some_and(|s| under(&s)) {
        out.push(tmp);
    }
    out
}

/// The data dir `Paths::from_env(instance)` would take under the environment `env` reads, and
/// the data root above it: `AGENT_FLEET_HOME` outright when set (root and dir are one), else
/// the platform data dir `XDG_DATA_HOME`/`HOME` spell, and `instances/<instance>` under it for
/// a named instance. A relative path resolves against the daemon's own cwd, which `kill`
/// cannot know, and `None` proves nothing: the dir cannot be compared, so the daemon stays
/// refused.
fn data_dir_of(env: &dyn Fn(&str) -> Option<String>, instance: &str) -> Option<(PathBuf, PathBuf)> {
    let both = |base: PathBuf| Some((base.clone(), crate::client::instance_dir(&base, instance)));
    if let Some(home) = env("AGENT_FLEET_HOME") {
        let home = PathBuf::from(home);
        return home.is_absolute().then_some((home.clone(), home));
    }
    both(crate::platform::data_dir(env)?)
}

/// Whether an `agent-fleet` process proves a test daemon — a `hub` or `host` nobody could
/// mistake for a registered instance's: its instance (argv `--instance`, else
/// `AGENT_FLEET_INSTANCE` in its environment) is none `registered` names, its data dir
/// (`AGENT_FLEET_HOME`, else the platform dir its environment spells) is none of the
/// registered dirs and none another instance under the daemon's own data root owns either,
/// and — positive evidence, not absence — its data dir sits under one of `grounds` (the
/// machine's temp roots, a tree the caller holds) or `own`. `own` are the per-agent grounds (a
/// retired agent's worktree and fleet scratch, the caller's own tree, a led agent's scratch):
/// only there may a daemon of the default instance name count, never under a bare temp root
/// (#891). The dir check still refuses one whose data dir is a registered instance's, the
/// default's included. `registered` pairs each listed instance's
/// name with its resolved data dir (`client::Paths::instance_dirs`: the platform base, which
/// ignores `AGENT_FLEET_HOME` but on Linux follows the caller's `XDG_DATA_HOME`, so absence
/// from it is never evidence). An argv or environment `kill` cannot read proves
/// nothing: the process stays a daemon.
pub fn test_daemon(
    name: &str,
    args: Option<&str>,
    registered: &[(String, String)],
    env: &dyn Fn(&str) -> Option<String>,
    grounds: &[String],
    own: &[String],
) -> bool {
    let real = crate::scan::real;
    test_daemon_by(name, args, registered, env, grounds, own, &real)
}

/// `test_daemon` with the caller's `real`, which every path of the daemon and every registered
/// one goes through before it is compared (`ScratchDir::resolve`).
pub fn test_daemon_by(
    name: &str,
    args: Option<&str>,
    registered: &[(String, String)],
    env: &dyn Fn(&str) -> Option<String>,
    grounds: &[String],
    own: &[String],
    real: &dyn Fn(&str) -> String,
) -> bool {
    if name != "agent-fleet" {
        return false;
    }
    let Some(args) = args else {
        return false;
    };
    if !matches!(fleet_subcommand(args), Some("hub" | "host")) {
        return false;
    }
    // #800: a hub on its own `--db` inside a per-agent ground serves no instance's hub file
    // (`hub_file_for`), whatever data dir its environment spells: it is that agent's throwaway.
    // Only an absolute db outside every registered data dir proves it.
    if fleet_subcommand(args) == Some("hub")
        && let Some(db) = flag_value(args, "--db").filter(|d| Path::new(d).is_absolute())
    {
        let db = real(db);
        if own.iter().any(|g| crate::scan::inside(&db, g))
            && !registered
                .iter()
                .any(|(_, d)| crate::scan::inside(&db, d) || crate::scan::inside(&db, &real(d)))
        {
            return true;
        }
    }
    let instance = flag_value(args, "--instance")
        .map(str::to_string)
        .or_else(|| env("AGENT_FLEET_INSTANCE"))
        .unwrap_or_else(|| crate::client::DEFAULT_INSTANCE.to_string());
    if !crate::client::valid_instance_name(&instance) {
        return false;
    }
    let Some((base, dir)) = data_dir_of(env, &instance) else {
        return false;
    };
    let (base, dir) = (real(&base.to_string_lossy()), real(&dir.to_string_lossy()));
    // Absence from the list is never evidence of a test: the data dir must sit somewhere
    // provably disposable.
    let under = |gs: &[String]| gs.iter().any(|g| crate::scan::inside(&dir, g));
    let in_own = under(own);
    if !in_own && !under(grounds) {
        return false;
    }
    let by_name = |n: &str| n == instance && !(in_own && n == crate::client::DEFAULT_INSTANCE);
    if registered
        .iter()
        .any(|(n, d)| by_name(n) || d == &dir || real(d) == dir)
    {
        return false;
    }
    // The daemon's own data root may be a deployment the caller's list never saw: every
    // other instance under it registers — the daemon's own entry proves nothing, and the
    // root itself (`dir == base`, an `AGENT_FLEET_HOME`) is no instance's dir. A root that
    // cannot be listed whole proves nothing either.
    let Some(own) = crate::client::Paths::instance_dirs_in(Path::new(&base)) else {
        return false;
    };
    !own.iter()
        .any(|(n, d)| d != &base && (n == &instance || d == &dir) && !(n == &instance && d == &dir))
}

/// Why the hub `args` runs is not the throwaway of the session that records the scratchpads
/// `pads` (#2033): its `--db` and `--token-file` both lie in them and in no registered
/// instance's data dir, and no agent (`clients`: the `AGENT_FLEET_HUB` of each) talks to it.
pub fn scratchpad_hub(
    args: &str,
    pads: &[String],
    registered: &[(String, String)],
    clients: &[String],
) -> std::result::Result<(), String> {
    for flag in ["--db", "--token-file"] {
        let Some(file) = flag_value(args, flag).filter(|f| Path::new(f).is_absolute()) else {
            return Err(format!("it names no absolute {flag}"));
        };
        let file = crate::scan::real(file);
        if !pads.iter().any(|p| crate::scan::inside(&file, p)) {
            return Err(format!("its {flag} is not in your session's scratchpad"));
        }
        if let Some((name, _)) = registered
            .iter()
            .find(|(_, d)| crate::scan::inside(&file, d))
        {
            return Err(format!("its {flag} is instance {name}'s"));
        }
    }
    // `--listen` is repeatable: an agent on any of its addresses is served.
    let mut words = args.split_whitespace();
    let mut ports = Vec::new();
    while let Some(w) = words.next() {
        let value = match w.strip_prefix("--listen") {
            Some("") => words.next(),
            rest => rest.and_then(|r| r.strip_prefix('=')),
        };
        if let Some((_, port)) = value.and_then(|v| v.rsplit_once(':')) {
            ports.push(format!(":{port}"));
        }
    }
    if ports.is_empty() {
        return Err("it names no --listen port".into());
    }
    let talks = |urls: &String| {
        urls.split(',')
            .any(|u| ports.iter().any(|p| u.trim_end_matches('/').ends_with(p)))
    };
    if clients.iter().any(talks) {
        return Err("an agent talks to it".into());
    }
    Ok(())
}

/// `scratchpad_hub` of each hub among `pids`. One that passes is a test daemon (`is_test`) of
/// the caller's own (`marked`); the answers say why the others are not.
pub fn admit_scratchpad_hubs(
    t: &Table,
    pids: &[u32],
    pads: &[String],
    registered: &[(String, String)],
    clients: &[String],
    marked: &mut std::collections::HashSet<u32>,
    is_test: &mut HashMap<u32, bool>,
) -> HashMap<u32, std::result::Result<(), String>> {
    let mut said = HashMap::new();
    for &pid in pids {
        let Some(args) = t
            .get(&pid)
            .filter(|p| p.name == "agent-fleet")
            .and_then(|p| p.args.as_deref())
            .filter(|a| fleet_subcommand(a) == Some("hub"))
        else {
            continue;
        };
        let why = scratchpad_hub(args, pads, registered, clients);
        if why.is_ok() {
            marked.insert(pid);
            is_test.insert(pid, true);
        }
        said.insert(pid, why);
    }
    said
}

/// Every process on this machine: pid → parent and name.
pub type Table = HashMap<u32, Proc>;

/// The agent programs, wherever they run: anything running one of these outside a herdr pane is
/// unmanaged.
pub(crate) use crate::program::{CURSOR, GROK, processes as agents};
/// Terminal multiplexers whose panes hold agents.
const MUX: &[&str] = &["herdr"];

/// `ps -A -o pid= -o ppid= -o comm=`, on Linux and macOS alike: who runs under whom, by
/// name. Two processes at most, so a key typed into a pane can wait for it (#1748); `table`
/// also asks for each process's service and the fleet's own argv.
pub fn names() -> Result<Table> {
    let out = std::process::Command::new("ps")
        .args(["-A", "-o", "pid=", "-o", "ppid=", "-o", "comm="])
        .output()
        .context("run ps")?;
    if !out.status.success() {
        bail!("ps failed: {}", String::from_utf8_lossy(&out.stderr));
    }
    let mut t = parse_ps(&String::from_utf8_lossy(&out.stdout));
    let candidates: Vec<u32> = t
        .iter()
        .filter(|(_, p)| may_be_renamed(&p.name))
        .map(|(&pid, _)| pid)
        .collect();
    for (pid, argv) in crate::scan::argvs_of(&candidates) {
        if let Some(p) = t.get_mut(&pid) {
            name_program(pid, &mut p.name, || argv);
        }
    }
    Ok(t)
}

/// `names`, with what a refusal to kill reads besides.
pub fn table() -> Result<Table> {
    let mut t = names()?;
    let pids: Vec<u32> = t.keys().copied().collect();
    for (pid, unit) in crate::platform::services(&pids) {
        if let Some(p) = t.get_mut(&pid) {
            p.service = Some(unit);
        }
    }
    for (&pid, p) in t.iter_mut() {
        if p.name == "agent-fleet" {
            p.args = crate::scan::args_of(pid).ok().flatten();
        }
    }
    Ok(t)
}

/// The names that do not say which program runs: only such a process has its argv read.
fn may_be_renamed(name: &str) -> bool {
    matches!(name, "MainThread" | "node" | "agent") || name.starts_with(GROK_BINARY)
}

/// What Grok Build's file is called, whatever link started it (`agent-host-<version>-<os>`).
/// `comm` cuts it to 15 characters on Linux.
const GROK_BINARY: &str = "agent-host";

/// Names a process by the agent program it runs, where its own name does not.
pub(crate) fn name_program<S: AsRef<str>>(
    pid: u32,
    name: &mut String,
    argv: impl FnOnce() -> Vec<S>,
) {
    if !may_be_renamed(name) {
        return;
    }
    if name.starts_with(GROK_BINARY) {
        *name = GROK.to_string();
        return;
    }
    let argv = argv();
    // `agent` is Cursor's and Grok's alike: the file behind it tells them apart.
    if name == "agent" {
        let file = crate::scan::exe_of(pid)
            .map(|(exe, _)| std::path::PathBuf::from(exe))
            .or_else(|| {
                let argv0 = std::path::Path::new(argv.first()?.as_ref());
                argv0.is_absolute().then(|| argv0.canonicalize().ok())?
            });
        if file.is_some_and(|f| {
            f.file_name()
                .is_some_and(|n| n.to_string_lossy().starts_with(GROK_BINARY))
        }) {
            *name = GROK.to_string();
            return;
        }
    }
    name_cursor(name, || argv);
}

/// Names a process `cursor-agent` when it is Cursor's CLI. Its launcher is a shell script that
/// `exec -a`s the bundled node on `<install>/index.js`, so the process is called `MainThread`
/// on Linux (`node` on an older node), and `agent` on macOS when started by that other name.
/// The proof is the script node runs, never the process name: a plain node or the Cursor
/// desktop app stays what it was. Its `worker-server` child is not the agent: it may outlive
/// one, so it must stay a process the fleet can stop.
fn name_cursor<S: AsRef<str>>(name: &mut String, argv: impl FnOnce() -> Vec<S>) {
    let argv = argv();
    let mut words = argv.iter().map(AsRef::as_ref);
    let Some(argv0) = words.next() else { return };
    let Some(script) = words.find(|w| !w.starts_with('-')) else {
        return;
    };
    if script.ends_with("/index.js")
        && (script.contains("/cursor-agent/versions/") || argv0.rsplit('/').next() == Some(CURSOR))
        && words.next() != Some("worker-server")
    {
        *name = CURSOR.to_string();
    }
}

pub fn parse_ps(s: &str) -> Table {
    s.lines()
        .filter_map(|l| {
            let mut f = l.split_whitespace();
            let pid = f.next()?.parse().ok()?;
            let ppid = f.next()?.parse().ok()?;
            let comm = f.collect::<Vec<_>>().join(" ");
            // macOS gives a path, and a login shell is `-zsh`.
            let name = comm.rsplit('/').next()?.trim_start_matches('-').to_string();
            Some((
                pid,
                Proc {
                    ppid,
                    name,
                    args: None,
                    service: None,
                },
            ))
        })
        .collect()
}

fn name(t: &Table, pid: u32) -> &str {
    t.get(&pid).map_or("?", |p| p.name.as_str())
}

fn parent(t: &Table, pid: u32) -> Option<u32> {
    t.get(&pid).map(|p| p.ppid).filter(|&p| p != pid && p > 0)
}

/// Parent, grandparent… up to the root. Bounded, so a cycle in a racy table cannot hang it.
fn ancestors(t: &Table, pid: u32) -> Vec<u32> {
    let mut out = Vec::new();
    let mut at = pid;
    while let Some(p) = parent(t, at) {
        if out.contains(&p) || out.len() > 512 {
            break;
        }
        out.push(p);
        at = p;
    }
    out
}

fn is_mux(t: &Table, pid: u32) -> bool {
    MUX.contains(&name(t, pid))
}

/// A shell a multiplexer opened for a pane.
fn is_pane(t: &Table, pid: u32) -> bool {
    parent(t, pid).is_some_and(|p| is_mux(t, p))
}

/// Whether `pid` goes by an agent program's name.
pub fn is_agent_program(t: &Table, pid: u32) -> bool {
    agents().contains(&name(t, pid))
}

/// Whether the process `me` is a person's own command (#2674): at a terminal, with its parents
/// readable up to the first one (init, or in a container the one `docker exec` started) and no
/// agent program among them. The environment is not asked, so
/// unsetting it changes nothing. A rule of good faith, not a lock. `Err` says which failed.
pub(crate) fn person(t: &Table, me: u32, terminal: bool) -> Result<(), &'static str> {
    if !terminal {
        return Err("standard input is not a terminal");
    }
    let above = ancestors(t, me);
    let top = above.last().copied().unwrap_or(me);
    if t.get(&top).is_none_or(|p| p.ppid != 0) {
        return Err("this command's parent processes cannot be read up to the first one");
    }
    if above.iter().any(|&p| is_agent_program(t, p)) {
        return Err("an agent program is among this command's parent processes");
    }
    Ok(())
}

/// Whether this very command is a person's own ([`person`]); `Err` says why it is taken for an
/// agent's.
pub(crate) fn person_here() -> Result<(), String> {
    use std::io::IsTerminal;
    let table = names().map_err(|e| format!("the processes cannot be read: {e:#}"))?;
    let terminal = std::io::stdin().is_terminal();
    person(&table, std::process::id(), terminal).map_err(str::to_string)
}

/// An agent: a known agent program, or whatever a pane's shell runs.
fn is_agent(t: &Table, pid: u32) -> bool {
    agents().contains(&name(t, pid)) || parent(t, pid).is_some_and(|p| is_pane(t, p))
}

/// The agent whose process tree holds `pid`: its nearest agent ancestor.
pub(crate) fn agent_of(t: &Table, pid: u32) -> Option<u32> {
    ancestors(t, pid).into_iter().find(|&a| is_agent(t, a))
}

/// The command `pid` is part of: the shell an agent runs it in (`pid` or its nearest ancestor
/// right under an agent); `None` when no agent is above it.
pub fn command_of(t: &Table, pid: u32) -> Option<u32> {
    std::iter::once(pid)
        .chain(ancestors(t, pid))
        .find(|&p| parent(t, p).is_some_and(|a| is_agent(t, a)))
}

/// Whether `pid` was started from the caller's own pane (#1241): its environment carries the
/// pane pair (`HERDR_SESSION` + `HERDR_PANE_ID`) that the caller's agent process `agent` was
/// launched with, and it started after that agent did, so an earlier incarnation's leftovers in
/// the same pane are not the caller's. The pair is read from the agent process, never from the
/// caller's own environment, which a `kill` call could set. An unreadable environment or start
/// proves nothing. Wherever its cwd: the session scratch, a clone in a cache dir, a test's
/// temp dir.
pub(crate) fn from_own_pane(
    pid: u32,
    agent: u32,
    marks: &dyn Fn(u32) -> Option<crate::scan::Marks>,
    started: &dyn Fn(u32) -> Option<chrono::DateTime<chrono::Utc>>,
) -> bool {
    let Some(pane) = marks(agent).and_then(|m| m.pane) else {
        return false;
    };
    marks(pid).and_then(|m| m.pane).as_ref() == Some(&pane)
        && matches!((started(pid), started(agent)), (Some(p), Some(a)) if p >= a)
}

/// Whether `p` is an `agent-fleet` command, not a daemon (#1241): its argv reads and names a
/// subcommand other than `hub` or `host` (a test's `dev clean`, a `tell`). An unread argv
/// proves nothing.
pub fn fleet_cli(p: &Proc) -> bool {
    p.name == "agent-fleet"
        && p.args
            .as_deref()
            .and_then(fleet_subcommand)
            .is_some_and(|c| c != "hub" && c != "host")
}

/// No process hides its environment here (`kill/hidden.rs` is Linux's).
#[cfg(not(target_os = "linux"))]
pub fn hides(_: u32) -> bool {
    false
}

#[cfg(not(target_os = "linux"))]
pub fn own_hidden_host(
    _: u32,
    _: &Proc,
    _: &[(String, String)],
    _: &[String],
    _: &[String],
) -> bool {
    false
}

/// What a refusal of a process that hides its environment adds: the way to stop the next one.
pub fn hidden_hint(t: &Table, pid: u32) -> Option<&'static str> {
    let p = t.get(&pid)?;
    if p.name == "agent-fleet" {
        return (p.args.as_deref().and_then(fleet_subcommand) == Some("host")).then_some(
            "it hides its environment, and no database in your worktree or fleet scratch folder \
             (its AGENT_FLEET_HOME) proves it your scratch host",
        );
    }
    (agent_of(t, pid).is_none() && never_killable(t, pid).is_none()).then_some(
        "it hides its environment, so nothing proves it yours: start such a program with \
         `agent-fleet run --detach`, which records it",
    )
}

/// What a refusal of a hub or host adds: who stops one, and how to start the next (#1440).
pub fn daemon_hint(t: &Table, pid: u32) -> Option<&'static str> {
    let p = t.get(&pid).filter(|p| p.name == "agent-fleet")?;
    matches!(
        p.args.as_deref().and_then(fleet_subcommand),
        Some("hub" | "host")
    )
    .then_some(
        "if it is a test one from `./dev up`, run `./dev down --release` in the checkout that \
         started it; start the next one with `./dev up hub host`, never by hand",
    )
}

/// A process of a session multiplexer (`scan::mux_of`), whose sessions may be anybody's.
fn of_mux(t: &Table, pid: u32) -> bool {
    crate::scan::mux_of(name(t, pid)).is_some()
}

/// Why no caller may ever signal `pid`: an agent, a pane, a multiplexer or daemon, or anything
/// above one. What the watch reports hung must pass this, or its own `kill` line is refused.
/// Every `agent-fleet` process counts a daemon here: a test daemon is only the named caller's
/// own (`judge_in` proves whose), and the watch and the sweep never signal one either.
pub fn never_killable(t: &Table, pid: u32) -> Option<String> {
    protected(t, 0, pid, &|_| false).or_else(|| {
        of_mux(t, pid).then(|| {
            let role = crate::scan::mux_role(name(t, pid));
            format!("a multiplexer {role}: what runs in it may be a person's")
        })
    })
}
/// Why `pid` must never be signalled by `me`, if it must not. `test_daemon` exempts a provable
/// test daemon from the daemon refusal; the judge's ownership rules still decide whose it is.
fn protected(t: &Table, me: u32, pid: u32, test_daemon: &dyn Fn(u32) -> bool) -> Option<String> {
    let what = |p: u32| -> Option<&'static str> {
        if is_mux(t, p) {
            Some("a terminal multiplexer")
        } else if is_pane(t, p) {
            Some("a multiplexer pane's shell")
        } else if is_agent(t, p) {
            Some("an agent")
        } else if name(t, p) == "agent-fleet" && p != me && !stray_host(t, p) && !test_daemon(p) {
            Some("an agent-fleet daemon")
        } else {
            None
        }
    };
    if pid <= 1 {
        return Some(format!("pid {pid} is the system's"));
    }
    if pid == me {
        return Some("that is this command".into());
    }
    if ancestors(t, me).contains(&pid) {
        let chain: Vec<&str> = ancestors(t, me)
            .into_iter()
            .take_while(|&a| a != pid)
            .chain([pid])
            .map(|a| name(t, a))
            .collect();
        return Some(format!(
            "pid {pid} ({}) is your own ancestor ({}): killing it kills you",
            name(t, pid),
            chain.join(" → ")
        ));
    }
    if let Some(w) = what(pid) {
        return Some(format!("pid {pid} ({}) is {w}", name(t, pid)));
    }
    if let Some(unit) = t.get(&pid).and_then(|x| x.service.as_deref()) {
        return Some(format!(
            "pid {pid} ({}) is service-managed by {unit}",
            name(t, pid)
        ));
    }
    t.keys()
        .copied()
        .filter(|&p| what(p).is_some())
        .find_map(|p| {
            ancestors(t, p).contains(&pid).then(|| {
                format!(
                    "pid {pid} ({}) is an ancestor of {} {p} ({})",
                    name(t, pid),
                    what(p).unwrap_or_default(),
                    name(t, p)
                )
            })
        })
}

/// Whether `me` may signal `pid`. `proved(foreign)` asks whether the log proves `pid` may go:
/// outside every agent's tree (`foreign` false) an orphan doctor proved or a hung report
/// counts; inside another agent's tree (`foreign` true) only a hung report does.
#[cfg(test)]
fn judge(
    t: &Table,
    me: u32,
    pid: u32,
    proved: impl Fn(bool) -> bool,
) -> std::result::Result<(), String> {
    judge_in(t, me, pid, proved, &Homes::default(), &|_| None, &|_| false)
}

/// Why `pid` is never signalled when it or an ancestor is an ssh ControlMaster: the master and
/// its ProxyCommand serve every session on its socket, a remote bridge included, though init is
/// the master's parent. `args` reads a pid's argv (`scan::args_of`); one it cannot read refuses.
pub fn ssh_master_refusal(
    t: &Table,
    pid: u32,
    args: &dyn Fn(u32) -> std::result::Result<Option<String>, String>,
) -> Option<String> {
    for p in std::iter::once(pid).chain(ancestors(t, pid)) {
        match args(p) {
            Err(e) => {
                return Some(format!(
                    "pid {pid}: the argv of {p} is unreadable ({e}), so it may be an ssh \
                     ControlMaster's"
                ));
            }
            Ok(a) if crate::scan::ssh_master(a.as_deref()) => {
                let what = if p == pid {
                    "is".to_string()
                } else {
                    format!("runs under {p}, which is")
                };
                return Some(format!(
                    "pid {pid} ({}) {what} an ssh ControlMaster: killing it cuts every session \
                     on its socket",
                    name(t, pid)
                ));
            }
            Ok(_) => {}
        }
    }
    None
}

/// An orphan: its parent is init, or a user's service manager.
fn is_orphan(t: &Table, pid: u32) -> bool {
    t.get(&pid).is_some_and(|p| {
        p.ppid == 1 || (p.ppid > 1 && matches!(name(t, p.ppid), "systemd" | "launchd"))
    })
}

fn inside(dir: &str, root: &str) -> bool {
    dir == root || dir.strip_prefix(root).is_some_and(|r| r.starts_with('/'))
}

/// Where the fleet assigned agents to work (their spawn worktrees, or where their host first saw a
/// hand-started one), never where the caller or its pane stands now: a caller that `cd`s
/// into another agent's worktree gains nothing.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct Homes {
    /// The caller's recorded worktree; `None` fails closed.
    pub mine: Option<String>,
    /// Worktrees recorded for other agents.
    pub others: Vec<String>,
    /// Trees on this host the caller holds besides `mine` (`held_trees`): a process whose
    /// cwd is in one is the caller's own, whatever its ancestry (a job it started over ssh).
    pub held: Vec<String>,
    /// Login shells on this host (`login_shells`): a person's session, never held ground.
    pub sessions: Vec<u32>,
    /// Pids attribution gives the caller (#224/#449): its env-marked processes, its
    /// `run --detach` groups' members, and everything under either — its detached jobs
    /// wherever they reparented, and the leftovers of a tree it killed (#143).
    pub marked: std::collections::HashSet<u32>,
    /// Those of `marked` in a tree proven a test's own (`standin`): the one way a multiplexer
    /// server is the caller's.
    pub proven: std::collections::HashSet<u32>,
    /// The caller's declared role: a domain-lead or the root-coordinator may kill a proven
    /// orphan whose cwd is in no worktree recorded for another agent, as `keep` already allows.
    pub level: Option<crate::event::Level>,
    /// Every tree the fleet knows here, and those of them that are main checkouts.
    pub trees: Vec<String>,
    pub mains: Vec<String>,
    /// Whose each named pid is by its marks (#3083). One that is missing counts as unmarked.
    pub claims: std::collections::HashMap<u32, Claim>,
}

/// Whose a process is by its marks (`Attrib::whose`), as the caller of `kill` sees it. A mark
/// refuses or names; it gives no right that its folder does not give.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Claim {
    Mine,
    /// Another agent, which is up.
    Other(String),
    /// An agent that is gone and handed its work to nobody.
    Gone,
    Unmarked,
    Unread,
}

impl Claim {
    /// `whose` for the agent `me`, by the name the marked agent has now: a predecessor's job is
    /// its successor's, after a rename and after a handover. `keep` and `kill` both ask this.
    pub fn of(s: &crate::state::State, me: &str, whose: crate::scan::Whose) -> Self {
        use crate::scan::Whose;
        match whose {
            Whose::Nobody => Self::Unmarked,
            Whose::Unread => Self::Unread,
            Whose::Agent(id) => match s.now_named(&id) {
                id if id == me => Self::Mine,
                id if s.agents.contains_key(&id) => Self::Other(id),
                _ => Self::Gone,
            },
        }
    }

    /// The agent that is up and owns it by its marks.
    pub fn owner(&self, me: &str) -> Option<String> {
        match self {
            Self::Mine => Some(me.into()),
            Self::Other(id) => Some(id.clone()),
            Self::Gone | Self::Unmarked | Self::Unread => None,
        }
    }
}

/// Whether `pid`, started at `started`, is a leftover of a tree `agent` itself killed (#143): the
/// `proc.killed` record names this attempt and this agent.
pub fn killed_by(
    killed: &std::collections::BTreeMap<String, crate::state::KilledProc>,
    host: &str,
    agent: &str,
    pid: u32,
    started: Option<chrono::DateTime<chrono::Utc>>,
) -> bool {
    killed
        .get(&format!("{host}:{pid}"))
        .is_some_and(|k| k.agent == agent && Some(k.started) == started)
}

/// The processes `table` shows at or under `roots`, each with the start the table read: what a
/// kill of `roots` records (`proc.killed`). A zombie or one with no start proves nothing and is left out.
pub fn killed_tree(
    table: &crate::scan::Procs,
    roots: &std::collections::HashSet<u32>,
) -> Vec<crate::event::KilledPid> {
    let mut out: Vec<_> = table
        .0
        .iter()
        .filter(|(pid, p)| !p.zombie && table.under_any(**pid, roots))
        .filter_map(|(pid, p)| {
            Some(crate::event::KilledPid {
                pid: *pid,
                started: p.started?,
            })
        })
        .collect();
    out.sort_unstable_by_key(|k| k.pid);
    out.truncate(crate::event::MAX_KILLED_PIDS);
    out
}

/// Every login shell here: argv[0] starts with `-` (`-bash`, `-zsh`), as sshd and terminals
/// start one for a person. `ps`'s `comm` drops the dash on Linux, so argv is read.
pub fn login_shells() -> Result<Vec<u32>> {
    let out = std::process::Command::new("ps")
        .args(["-A", "-ww", "-o", "pid=", "-o", "args="])
        .output()
        .context("run ps")?;
    if !out.status.success() {
        bail!("ps failed: {}", String::from_utf8_lossy(&out.stderr));
    }
    Ok(parse_logins(&String::from_utf8_lossy(&out.stdout)))
}

fn parse_logins(s: &str) -> Vec<u32> {
    s.lines()
        .filter_map(|l| {
            let mut f = l.split_whitespace();
            let pid = f.next()?.parse().ok()?;
            f.next()?.starts_with('-').then_some(pid)
        })
        .collect()
}

/// The trees among `trees` (this host's linked worktrees) that `me` holds: one whose spawn
/// record or marker names `me` (`recorded`), or, with no record or marker, one under herdr's
/// worktree dir `herdr_root` named for `me`'s short name and for no other of the `live`
/// agents, on any host (`scan::owner_name`, as #317 decided for orphans).
pub fn held_trees(
    me: &str,
    trees: &[String],
    recorded: &dyn Fn(&str) -> Option<String>,
    herdr_root: Option<&str>,
    live: &[&str],
) -> Vec<String> {
    let short = |id: &str| id.rsplit('/').next().unwrap_or(id).to_string();
    let names: Vec<String> = live.iter().map(|id| short(id)).collect();
    let mine = short(me);
    trees
        .iter()
        .filter(|t| match recorded(t) {
            Some(owner) => owner == me,
            None => {
                live.contains(&me)
                    && herdr_root.is_some_and(|r| inside(t, r) && t.as_str() != r)
                    && std::path::Path::new(t.as_str())
                        .file_name()
                        .and_then(|f| f.to_str())
                        .and_then(|dir| {
                            crate::scan::owner_name(dir, names.iter().map(String::as_str))
                        })
                        == Some(mine.as_str())
            }
        })
        .cloned()
        .collect()
}

/// The trees among `trees` (this host's linked worktrees) that no spawn record or marker gives to
/// anyone (`recorded`) and whose directory name gives to `me`, or to an agent `me` leads (`leads`),
/// through `named` (`cache::tree_owner`: full or compact name, any host, up or down): a gate tree
/// the agent's job over ssh left here. Another agent's tree on this host still wins (`held_in`).
pub fn named_trees(
    me: &str,
    trees: &[String],
    recorded: &dyn Fn(&str) -> Option<String>,
    named: &dyn Fn(&str) -> Option<String>,
    leads: &dyn Fn(&str) -> bool,
) -> Vec<String> {
    trees
        .iter()
        .filter(|t| recorded(t).is_none())
        .filter(|t| named(t).is_some_and(|o| o == me || leads(&o)))
        .cloned()
        .collect()
}

/// Whether `pid` is, or runs under, a person's session: a login shell (`-bash`, `-zsh`: what
/// sshd or a terminal starts for someone who logs in). An agent's
/// remote job is `ssh host cmd`, a non-login shell; a held tree never makes a person's shell,
/// or what they run in it, the agent's.
fn interactive(t: &Table, pid: u32, sessions: &[u32]) -> bool {
    std::iter::once(pid)
        .chain(ancestors(t, pid))
        .any(|p| sessions.contains(&p))
}

/// Why `pid`, a multiplexer server, is not the caller's: anybody may have started it there, or
/// work in it, so neither its folder nor a mark it carries says whose its sessions are. Only
/// one proven a test's own (`Homes::proven`) is the caller's. The same for a client, which a person
/// may be at. `None`: it is, or `pid` is no multiplexer's.
fn spared_server(t: &Table, pid: u32, homes: &Homes) -> Option<String> {
    (of_mux(t, pid) && !homes.proven.contains(&pid)).then(|| {
        format!(
            "pid {pid} ({}) is a multiplexer {}: what runs in it may be a person's. A test's \
             own is ended here when its socket is in your scratch folder and nobody is attached; \
             any other by the stop command of what started it",
            name(t, pid),
            crate::scan::mux_role(name(t, pid))
        )
    })
}

/// Why `pid`, in a multiplexer server, is not the caller's: its folder says nothing of whose it
/// is there, so it takes the caller's mark.
fn in_multiplexer(t: &Table, pid: u32, homes: &Homes) -> Option<String> {
    let server = ancestors(t, pid).into_iter().find(|&p| of_mux(t, p))?;
    (!homes.marked.contains(&pid)).then(|| {
        format!(
            "pid {pid} ({}) is not provably yours: it runs in the multiplexer {} {server} \
             ({}) and carries no mark of yours",
            name(t, pid),
            crate::scan::mux_role(name(t, server)),
            name(t, server)
        )
    })
}

/// The held tree (`Homes::held`) a cwd lies in, the deepest; None when it lies in none, or
/// when another agent's recorded tree holds it at the same depth or deeper.
pub fn held_in(homes: &Homes, at: Option<&str>) -> Option<String> {
    let at = at?;
    let tree = homes
        .held
        .iter()
        .filter(|h| inside(at, h))
        .max_by_key(|h| h.len())?;
    (!homes
        .others
        .iter()
        .any(|o| inside(at, o) && o.len() >= tree.len()))
    .then(|| tree.clone())
}

/// The worktree a recorded agent cwd lies in: the longest of `worktrees` containing it.
fn home_in<'a>(cwd: &str, worktrees: &'a [String]) -> Option<&'a String> {
    worktrees
        .iter()
        .filter(|w| inside(cwd, w))
        .max_by_key(|w| w.len())
}

/// `agents` are (id, assigned worktree, in-place) on this host; `worktrees` the paths the
/// fleet knows here, `mains` those of them that are a repository's main checkout. A main
/// checkout is never the caller's root except when its `--in-place` spawn recorded that checkout
/// as its home; otherwise its processes may be the human's (as in `doctor::killable`). The same
/// rule holds in `others`: a hand-started agent first seen in a main checkout claims nothing
/// there, so it takes no orphan from another agent (#358); a live `--in-place` agent still
/// protects its checkout. Another agent's assigned path that no fleet-known tree holds yet
/// counts in `others`, as `tree_owner` already rules for `keep`.
pub fn homes(
    me: &str,
    agents: &[(String, Option<String>, bool)],
    worktrees: &[String],
    mains: &[String],
) -> Homes {
    let home = |cwd: &Option<String>| cwd.as_deref().and_then(|c| home_in(c, worktrees)).cloned();
    Homes {
        held: Vec::new(),
        sessions: Vec::new(),
        proven: Default::default(),
        marked: std::collections::HashSet::new(),
        level: None,
        trees: worktrees.to_vec(),
        mains: mains.to_vec(),
        claims: std::collections::HashMap::new(),
        mine: agents
            .iter()
            .find(|(id, _, _)| id == me)
            .and_then(|(_, c, in_place)| home(c).filter(|w| *in_place || !mains.contains(w))),
        others: agents
            .iter()
            .filter(|(id, _, _)| id != me)
            .filter_map(|(_, c, in_place)| match home(c) {
                Some(w) => (*in_place || !mains.contains(&w)).then_some(w),
                None => c.clone(),
            })
            .collect(),
    }
}

/// `homes` over paths as the disk reports them. `worktrees` are this host's (path, repo)
/// pairs as the state stores them; every tree and assigned cwd is resolved through
/// `scan::real` before the match, and a tree counts as a main checkout when its resolved
/// path is its resolved repo — a symlinked stored path and a process cwd that spell the
/// same place differently still meet, or `home_in` finds no tree and neither the
/// main-checkout rule nor the caller's own root ever fires (#360).
pub fn homes_real(
    me: &str,
    agents: &[(String, Option<String>, bool)],
    worktrees: &[(String, String)],
) -> Homes {
    let real = |p: &String| crate::scan::real(p);
    let trees: Vec<String> = worktrees.iter().map(|(p, _)| real(p)).collect();
    let mains: Vec<String> = worktrees
        .iter()
        .filter(|(p, r)| real(p) == real(r))
        .map(|(p, _)| real(p))
        .collect();
    let agents: Vec<(String, Option<String>, bool)> = agents
        .iter()
        .map(|(id, w, in_place)| (id.clone(), w.as_ref().map(real), *in_place))
        .collect();
    homes(me, &agents, &trees, &mains)
}

/// Which agent a path belongs to: the one whose worktree is the deepest to contain it.
/// `assigned` are (agent id, recorded path) on this host as `State::assigned_worktree_details`
/// reports them — a spawn's worktree root or a hand-started agent's first-seen cwd —
/// resolved to a tree through `worktrees`, the fleet-known roots, when one holds it. Nobody's
/// when two agents have that tree, and in a main checkout (`mains`): a person works there too
/// (#3083).
pub fn tree_owner(
    assigned: &[(String, Option<String>)],
    worktrees: &[String],
    mains: &[String],
    at: &str,
) -> Option<String> {
    let holding: Vec<(&str, &String)> = assigned
        .iter()
        .filter_map(|(id, w)| {
            let w = w.as_deref()?;
            let root = home_in(w, worktrees).map_or(w, String::as_str);
            inside(at, root).then_some((root, id))
        })
        .collect();
    let (root, id) = *holding.iter().max_by_key(|(root, _)| root.len())?;
    let shared = holding.iter().any(|(r, i)| *r == root && *i != id);
    (!shared && !mains.iter().any(|m| m == root)).then(|| id.clone())
}

/// A keep's writer and owner must be agents the hub knows (`known`: up in this instance),
/// on any host: an agent whose pane is on another host keeps the job it started here over ssh
/// (#328). Who may keep what is `keep_owner`'s to decide.
pub fn keep_parties(
    me: &str,
    owner: &str,
    known: &dyn Fn(&str) -> bool,
) -> std::result::Result<(), String> {
    if !known(me) {
        return Err(format!(
            "{me} is no agent the hub knows up; who is keeping?"
        ));
    }
    if !known(owner) {
        return Err(format!(
            "the keep's owner {owner} is no agent the hub knows up"
        ));
    }
    Ok(())
}

/// Why a kill of a pid that no longer exists is refused: nothing was there to kill.
pub const GONE: &str = "no such process";

/// The agent a `keep` names as the process's owner. An owned pid keeps the worktree rule:
/// only its owner or a lead may keep it, and `--for` has no meaning there. A pid no
/// worktree owns is recorded for `--for` or, by default, the caller itself — but only the
/// named agent itself, a domain-lead or the root-coordinator may write that keep. `me_level`
/// is the caller's declared `agent.role` level, `is_lead_of` the owner's chain.
pub fn keep_owner(
    pid: u32,
    owner: Option<String>,
    for_agent: Option<&str>,
    me: &str,
    me_level: Option<crate::event::Level>,
    is_lead_of: impl Fn(&str) -> bool,
) -> std::result::Result<String, String> {
    use crate::event::Level;
    match owner {
        Some(owner) => {
            if let Some(named) = for_agent {
                return Err(format!(
                    "--for {named} names an owner only for a process that is no agent's; \
                     pid {pid} belongs to {owner}"
                ));
            }
            if me == owner || is_lead_of(&owner) {
                Ok(owner)
            } else {
                Err(format!(
                    "pid {pid} belongs to {owner}; only it or its lead may keep it"
                ))
            }
        }
        None => {
            let named = for_agent.unwrap_or(me);
            let standing = matches!(me_level, Some(Level::DomainLead | Level::RootCoordinator));
            if named == me || standing {
                Ok(named.to_string())
            } else {
                Err(format!(
                    "pid {pid} is owned by no worktree; only {named} itself, a domain-lead \
                     or the root-coordinator may keep it"
                ))
            }
        }
    }
}

/// Whether the orphan tree rooted at `proof` belongs in the caller's recorded worktree.
/// `pid` is the process the caller named; the proof may be that pid or one of its ancestors.
/// `test` is a provable test daemon: for it a lead's anywhere-in-an-unclaimed-tree rule does
/// not hold — only a worktree the caller owns proves the daemon the caller's.
fn orphan_in_worktree(
    t: &Table,
    pid: u32,
    proof: u32,
    homes: &Homes,
    cwd: &dyn Fn(u32) -> Option<String>,
    test: bool,
) -> std::result::Result<(), String> {
    let at = cwd(proof);
    // Where agents share a tree, or a person works too, the folder proves nothing.
    let tree = at.as_deref().and_then(|at| home_in(at, &homes.trees));
    let doubt = tree.and_then(|w| {
        if homes.mains.contains(w) {
            Some(format!(
                "in the main checkout {w} it may be a person's or another agent's"
            ))
        } else {
            (homes.mine.as_ref() == Some(w) && homes.others.contains(w))
                .then(|| format!("another agent has the worktree {w} too"))
        }
    });
    if let Some(doubt) = doubt {
        let why = match homes.claims.get(&pid) {
            Some(Claim::Mine | Claim::Gone | Claim::Other(_)) => None,
            Some(Claim::Unread) => Some("its environment cannot be read"),
            Some(Claim::Unmarked) | None => Some("it carries no agent's mark"),
        };
        if let Some(why) = why {
            return Err(format!(
                "pid {pid} ({}) is not provably yours: {why}, and {doubt}. A person can end it, or \
                 an agent once the watch has reported it hung",
                name(t, pid)
            ));
        }
    }
    let relation = if proof == pid {
        "it is an orphan".to_string()
    } else {
        format!("it descends from orphan {proof} ({})", name(t, proof))
    };
    let root = homes.mine.as_deref();
    let at = at.as_deref();
    if let Some(o) = at.and_then(|at| {
        homes
            .others
            .iter()
            .find(|o| Some(o.as_str()) != root && inside(at, o))
    }) {
        let what = if proof == pid {
            format!("is an orphan in {o}")
        } else {
            format!("descends from orphan {proof} ({}) in {o}", name(t, proof))
        };
        return Err(format!(
            "pid {pid} ({}) {what}, a worktree recorded for another agent",
            name(t, pid)
        ));
    }
    if let (Some(root), Some(at)) = (root, at)
        && inside(at, root)
    {
        return Ok(());
    }
    let lead = matches!(
        homes.level,
        Some(crate::event::Level::DomainLead | crate::event::Level::RootCoordinator)
    );
    if lead && at.is_some() && !test {
        return Ok(());
    }
    if at.is_none() {
        return Err(if proof == pid {
            format!(
                "pid {pid} ({}) is not yours: an orphan whose working directory is unknown",
                name(t, pid)
            )
        } else {
            format!(
                "pid {pid} ({}) is not yours: orphan {proof} ({}) has an unknown working directory",
                name(t, pid),
                name(t, proof)
            )
        });
    }
    let Some(root) = root else {
        return Err(format!(
            "pid {pid} ({}) is not yours: {relation}, but the fleet records no \
             worktree for you to attribute it to",
            name(t, pid)
        ));
    };
    let what = if proof == pid {
        "an orphan".to_string()
    } else {
        format!("in the tree of orphan {proof} ({})", name(t, proof))
    };
    Err(format!(
        "pid {pid} ({}) is not yours: {what} outside your worktree {root}",
        name(t, pid)
    ))
}

/// `judge`, plus the caller's recorded worktree (`homes`) and a working-directory lookup: a dev server the
/// agent backgrounded outlives its Bash shell and is adopted by init, so no ancestry ties it to
/// the agent any more; an orphan tree whose root's cwd is inside `tree` still is the caller's.
/// `test_daemon` exempts a provable test daemon (`test_daemon`) from the daemon refusal — the
/// same orphan/ownership rules then decide whether the caller may take it.
pub fn judge_in(
    t: &Table,
    me: u32,
    pid: u32,
    proved: impl Fn(bool) -> bool,
    homes: &Homes,
    cwd: &dyn Fn(u32) -> Option<String>,
    test_daemon: &dyn Fn(u32) -> bool,
) -> std::result::Result<(), String> {
    if !t.contains_key(&pid) {
        return Err(format!("pid {pid}: {GONE}"));
    }
    if let Some(why) = protected(t, me, pid, test_daemon) {
        return Err(why);
    }
    let mine = agent_of(t, me);
    // Outside any agent (a person's shell, ssh), what that shell started is the caller's own.
    let shell = parent(t, me).filter(|_| mine.is_none());
    match agent_of(t, pid) {
        Some(a) if Some(a) == mine => Ok(()),
        Some(_) if proved(true) => Ok(()),
        Some(a) => Err(format!(
            "pid {pid} ({}) belongs to another agent's process tree: {} {a}",
            name(t, pid),
            name(t, a)
        )),
        None if shell.is_some_and(|sh| ancestors(t, pid).contains(&sh)) => Ok(()),
        None if let Some(why) = spared_server(t, pid, homes) => Err(why),
        // A doctor proof takes any caller's orphan in an unowned tree — a test daemon
        // still needs a worktree the caller owns (orphan_in_worktree decides).
        None if proved(false) && !test_daemon(pid) => Ok(()),
        None if !homes.marked.contains(&pid)
            && let Some(Claim::Other(a)) = homes.claims.get(&pid) =>
        {
            Err(format!(
                "pid {pid} ({}) belongs to {a} by its mark; only it may end it",
                name(t, pid)
            ))
        }
        None if let Some(why) = in_multiplexer(t, pid, homes) => Err(why),
        None if !interactive(t, pid, &homes.sessions)
            && (held_in(homes, cwd(pid).as_deref()).is_some() || homes.marked.contains(&pid)) =>
        {
            Ok(())
        }
        None => {
            let orphan = std::iter::once(pid)
                .chain(ancestors(t, pid))
                .find(|&p| is_orphan(t, p));
            let Some(proof) = orphan else {
                return Err(format!(
                    "pid {pid} ({}) is not yours: no process of yours started it, doctor has not \
                     proved it an orphan and the watch has not reported it hung",
                    name(t, pid)
                ));
            };
            orphan_in_worktree(t, pid, proof, homes, cwd, test_daemon(pid))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::hook::agent_start;
    use super::*;
    use crate::event::Level;

    /// Before each key typed on the board a pane's agent is looked at this way: with no answer
    /// the whole process list is read in its place, as every Mac did (#3059).
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn one_process_is_named_as_the_whole_list_names_it() {
        let dir = tempfile::tempdir().unwrap();
        // As an agent program's own link: the file behind it has another name.
        let link = dir.path().join("claude");
        std::os::unix::fs::symlink("/bin/bash", &link).unwrap();
        // It waits on its stdin, which closes with the test.
        let mut child = std::process::Command::new(&link)
            .args(["-c", "read -r line"])
            .stdin(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        crate::wait_named(child.id(), "claude");
        let got = crate::platform::glance(child.id());
        let listed = names().map(|mut all| all.remove(&child.id()));
        child.kill().unwrap();
        child.wait().unwrap();
        let (got, listed) = (got.unwrap(), listed.unwrap().unwrap());
        assert_eq!((got.name.as_str(), got.zombie), ("claude", false));
        assert_eq!(got.ppid, std::process::id());
        assert_eq!((listed.name, listed.ppid), (got.name, got.ppid));
        assert_eq!(crate::platform::glance(child.id()), None, "gone");
    }

    /// #2456: a path counts by whole parts in one of the two spellings, a link turned since
    /// proves nothing, and a registered instance's data dir is no test's in either.
    #[test]
    fn a_scratch_is_matched_by_whole_parts_in_both_spellings() {
        let t = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(t.path()).unwrap();
        std::fs::create_dir(root.join("real")).unwrap();
        std::os::unix::fs::symlink(root.join("real"), root.join("link")).unwrap();
        let dir = ScratchDir::of(&root.join("link"), "agent:h/s/me").unwrap();
        let path = |p: &str| root.join(p).to_str().unwrap().to_string();
        assert_eq!(dir.real, path("real/s/me"));
        // The folder is not there: as after its deletion.
        for (spelled, is) in [
            ("link/s/me", Some("real/s/me")),
            ("link/s/me/data", Some("real/s/me/data")),
            ("real/s/me/data", Some("real/s/me/data")),
            ("link/s/me-too", None),
            ("real/s/me-too", None),
            ("link/s", None),
            ("gone/s/me", None),
            ("link/s/me/../me", None),
        ] {
            assert_eq!(dir.place(&path(spelled)), is.map(path), "{spelled}");
        }
        let own = [dir.real.clone()];
        let resolve = |p: &str| dir.resolve(p);
        let test = |home: &str, registered: &[(String, String)]| {
            let env = |k: &str| (k == "AGENT_FLEET_HOME").then(|| path(home));
            let args = Some("agent-fleet hub");
            test_daemon_by("agent-fleet", args, registered, &env, &[], &own, &resolve)
        };
        assert!(test("link/s/me/data", &[]));
        // A person's own, and a neighbour whose name begins the same.
        assert!(!test("person/data", &[]));
        assert!(!test("link/s/me-too/data", &[]));
        for spelled in ["link/s/me/data", "real/s/me/data"] {
            let registered = [("kept".to_string(), path(spelled))];
            for home in ["link/s/me/data", "real/s/me/data"] {
                assert!(!test(home, &registered), "{home} registered as {spelled}");
            }
        }
        // The link is turned to another folder in between.
        std::fs::remove_file(root.join("link")).unwrap();
        std::fs::create_dir(root.join("other")).unwrap();
        std::os::unix::fs::symlink(root.join("other"), root.join("link")).unwrap();
        assert_eq!(dir.place(&path("link/s/me/data")), None);
        assert!(!test("link/s/me/data", &[]));
        // Or leads nowhere.
        std::fs::remove_dir_all(root.join("other")).unwrap();
        assert!(!test("link/s/me/data", &[]));
    }

    /// #1440: the caller's own fleet scratch is its ground for a process no mark names; a
    /// link in its place, another agent's, a shared temp root and an unread cwd are not.
    #[test]
    fn a_process_in_the_callers_own_scratch_is_its_own() {
        let t = tempfile::tempdir().unwrap();
        let base = t.path().join("tmp");
        std::fs::create_dir_all(base.join("s/me")).unwrap();
        std::fs::create_dir_all(base.join("s/other")).unwrap();
        std::os::unix::fs::symlink(t.path(), base.join("s/linked")).unwrap();
        assert_eq!(scratch_ground(&base, "agent:h/s/linked"), None);
        let mine = scratch_ground(&base, "agent:h/s/me").unwrap();
        let other = scratch_ground(&base, "agent:h/s/other").unwrap();
        let proc = |ppid| Proc {
            ppid,
            name: "server".into(),
            args: None,
            service: None,
        };
        let table: Table = [(10, proc(1))].into();
        let homes = Homes {
            held: vec![mine.clone()],
            ..Homes::default()
        };
        let judged = |cwd: Option<String>| {
            judge_in(&table, 99, 10, |_| false, &homes, &|_| cwd.clone(), &|_| {
                false
            })
        };
        assert_eq!(judged(Some(format!("{mine}/data"))), Ok(()));
        for refused in [Some(other), Some(base.display().to_string()), None] {
            assert!(judged(refused.clone()).is_err(), "{refused:?}");
        }
    }

    /// #1241: what the caller's pane started after its agent is the caller's, wherever its cwd;
    /// another pane's, an earlier incarnation's and an unreadable one are not.
    #[test]
    fn a_process_from_the_callers_own_pane_is_its_own() {
        use chrono::{TimeZone, Utc};
        let pane = |p: &str| crate::scan::Marks {
            agent: None,
            pane: Some(("eait".into(), p.into())),
        };
        let marks = |pid: u32| match pid {
            10 => Some(pane("w1:p1")),                 // the caller's agent
            20 | 21 => Some(pane("w1:p1")),            // started from its pane
            30 => Some(pane("w2:p1")),                 // another pane
            40 => Some(crate::scan::Marks::default()), // no pane mark
            _ => None,                                 // unreadable
        };
        let at = |m: u32| Some(Utc.timestamp_opt(1_000 + i64::from(m), 0).unwrap());
        let started = |pid: u32| match pid {
            10 => at(10),
            20 => at(20),
            21 => at(5), // before the agent: an earlier incarnation's
            30 | 40 | 50 => at(30),
            _ => None,
        };
        assert!(from_own_pane(20, 10, &marks, &started));
        assert!(
            !from_own_pane(21, 10, &marks, &started),
            "older than the agent"
        );
        assert!(!from_own_pane(30, 10, &marks, &started), "another pane");
        assert!(!from_own_pane(40, 10, &marks, &started), "no mark");
        assert!(!from_own_pane(50, 10, &marks, &started), "unreadable");
        assert!(
            !from_own_pane(20, 50, &marks, &started),
            "caller's pane unknown"
        );
    }

    /// #1241: a test's `agent-fleet … dev clean` child is a command, not a daemon; `hub`,
    /// `host` and an unread argv stay daemons.
    #[test]
    fn an_agent_fleet_command_is_no_daemon_but_hub_and_host_are() {
        let p = |args: Option<&str>| Proc {
            ppid: 1,
            name: "agent-fleet".into(),
            args: args.map(str::to_string),
            service: None,
        };
        assert!(fleet_cli(&p(Some(
            "target/debug/agent-fleet --hub http://127.0.0.1:1 --host-name h dev clean"
        ))));
        assert!(!fleet_cli(&p(Some(
            "agent-fleet --instance x host --stuck-act"
        ))));
        assert!(!fleet_cli(&p(Some("agent-fleet hub"))));
        assert!(!fleet_cli(&p(None)));
    }

    #[test]
    fn an_ssh_control_master_and_its_proxy_are_never_killable() {
        let t: Table = [
            (
                1,
                Proc {
                    ppid: 0,
                    name: "launchd".into(),
                    args: None,
                    service: None,
                },
            ),
            (
                45,
                Proc {
                    ppid: 1,
                    name: "ssh".into(),
                    args: None,
                    service: None,
                },
            ),
            (
                46,
                Proc {
                    ppid: 45,
                    name: "nc".into(),
                    args: None,
                    service: None,
                },
            ),
            (
                47,
                Proc {
                    ppid: 1,
                    name: "ssh".into(),
                    args: None,
                    service: None,
                },
            ),
        ]
        .into();
        let args = |p: u32| -> std::result::Result<Option<String>, String> {
            Ok(match p {
                45 => Some("ssh: /tmp/cm/a1b2c3 [mux]".into()),
                46 => Some("nc host 22".into()),
                47 => Some("/usr/bin/ssh host true".into()),
                _ => None,
            })
        };
        let why = ssh_master_refusal(&t, 45, &args).unwrap();
        assert!(
            why.contains("pid 45") && why.contains("ControlMaster"),
            "{why}"
        );
        let why = ssh_master_refusal(&t, 46, &args).unwrap();
        assert!(why.contains("pid 46") && why.contains("45"), "{why}");
        assert_eq!(ssh_master_refusal(&t, 47, &args), None);
        // An argv kill cannot read fails closed.
        let blind = |_: u32| -> std::result::Result<Option<String>, String> { Err("ps".into()) };
        assert!(ssh_master_refusal(&t, 47, &blind).is_some());
    }

    /// herdr → pane shell → claude → Bash tool shell → script → agent-fleet kill, a second agent
    /// in another pane, and an unrelated daemon.
    fn fleet() -> Table {
        parse_ps(
            "1 0 /sbin/launchd
             100 1 /opt/homebrew/bin/herdr
             101 100 -zsh
             102 101 /Users/u/.local/bin/claude
             103 102 /bin/zsh
             104 103 bash
             105 104 agent-fleet
             106 102 node
             107 106 sleep
             201 100 -zsh
             202 201 devin-cli
             203 202 xcodebuild
             300 1 postgres
             301 1 agent-fleet
             500 1 herdr
             501 500 zsh",
        )
    }

    /// #143: a kill records the signalled roots and what ran under them, with starts; a zombie,
    /// a process with no start and an unrelated process stay out.
    #[test]
    fn a_killed_tree_is_the_roots_and_their_live_descendants() {
        use crate::scan::{Proc, Procs};
        let t0 = chrono::Utc::now();
        let p = |ppid, started, zombie| Proc {
            ppid,
            started,
            zombie,
            ..Default::default()
        };
        let table = Procs(
            [
                (10, p(1, Some(t0), false)),
                (11, p(10, Some(t0), false)),
                (12, p(11, Some(t0), false)),
                (13, p(10, None, false)),
                (14, p(10, Some(t0), true)),
                (20, p(1, Some(t0), false)),
            ]
            .into(),
        );
        let got: Vec<u32> = killed_tree(&table, &[10].into())
            .iter()
            .map(|k| k.pid)
            .collect();
        assert_eq!(got, [10, 11, 12]);
    }

    const ME: u32 = 105;

    #[test]
    fn the_incident_killing_the_parent_of_your_script_is_refused() {
        let t = fleet();
        for pid in [104, 103, 102] {
            let why = judge(&t, ME, pid, |_| true).unwrap_err();
            assert!(why.contains("your own ancestor"), "{pid}: {why}");
        }
        assert!(
            judge(&t, ME, 102, |_| true)
                .unwrap_err()
                .contains("bash → zsh → claude")
        );
    }

    #[test]
    fn a_stray_host_in_an_agents_tree_is_killable_and_the_real_host_is_not() {
        // #302: an agent's throwaway `timeout 20m target/debug/agent-fleet host …` (108 → 109).
        let mut t = fleet();
        for (pid, ppid, name) in [(108, 103, "timeout"), (109, 108, "agent-fleet")] {
            t.insert(
                pid,
                Proc {
                    ppid,
                    name: name.into(),
                    args: None,
                    service: None,
                },
            );
        }
        let args =
            |t: &mut Table, pid: u32, a: &str| t.get_mut(&pid).unwrap().args = Some(a.into());
        args(
            &mut t,
            109,
            "target/debug/agent-fleet --host-name proof host --repo o/r=/w",
        );
        args(&mut t, 301, "/u/.cargo/bin/agent-fleet host");
        assert!(stray_host(&t, 109));
        assert_eq!(never_killable(&t, 109), None);
        assert_eq!(never_killable(&t, 108), None, "its timeout wrapper too");
        // The supervised host, outside every agent, stays protected.
        assert!(!stray_host(&t, 301));
        assert!(
            never_killable(&t, 301)
                .unwrap()
                .contains("agent-fleet daemon")
        );
        // Any other fleet command in an agent's tree is no stray host.
        args(&mut t, 109, "agent-fleet merge o/r#7 abc");
        assert!(!stray_host(&t, 109));
        assert!(
            never_killable(&t, 108)
                .unwrap()
                .contains("ancestor of an agent-fleet daemon")
        );
        // Once the agent's shell exits, `timeout` is reparented to init: the build path still
        // marks the stray; the installed binary there stays protected.
        args(&mut t, 109, "target/debug/agent-fleet host --repo o/r=/w");
        t.get_mut(&108).unwrap().ppid = 1;
        assert!(stray_host(&t, 109));
        assert_eq!(never_killable(&t, 108), None);
        args(&mut t, 109, "/u/.cargo/bin/agent-fleet host");
        assert!(!stray_host(&t, 109), "no agent above it, not a build");
        // Inside an agent's tree, even the installed binary is a stray.
        t.get_mut(&108).unwrap().ppid = 103;
        assert!(stray_host(&t, 109));
        // An unread argv proves nothing: protected.
        t.get_mut(&109).unwrap().args = None;
        assert!(never_killable(&t, 109).is_some());
        assert_eq!(
            fleet_subcommand("agent-fleet --as=a:b/c/d --hub x host"),
            Some("host")
        );
    }

    /// #840: an isolated test daemon — a `hub`/`host` on an instance no `agent-fleet
    /// instances` names, with a data dir none of them owns — orphaned in the caller's
    /// worktree is the caller's own. A registered instance's daemon, a "test" name pointed
    /// at a registered data dir, and an unreadable environment all stay refused.
    #[test]
    fn a_test_daemon_is_the_callers_but_a_real_hub_stays_refused() {
        let mut t = fleet();
        for (pid, args) in [
            (
                601,
                "agent-fleet --instance bench hub --listen 127.0.0.1:7715",
            ),
            (602, "/u/.cargo/bin/agent-fleet hub"),
            (603, "agent-fleet host --repo o/r=/w"),
            (604, "agent-fleet --instance bogus hub"),
            (605, "agent-fleet --instance zzz host --repo o/r=/w"),
            (606, "agent-fleet --instance zzz hub"),
            (607, "agent-fleet --instance bench hub"),
            (608, "agent-fleet --instance bench hub"),
            (609, "agent-fleet --instance bench hub"),
            (610, "agent-fleet --instance tmpi hub"),
            (611, "agent-fleet --instance bench hub"),
        ] {
            t.insert(
                pid,
                Proc {
                    ppid: 1,
                    name: "agent-fleet".into(),
                    args: Some(args.into()),
                    service: None,
                },
            );
        }
        let registered: Vec<(String, String)> = [
            ("default", "/data/agent-fleet"),
            ("web", "/data/agent-fleet/instances/web"),
            ("tmpi", "/tmp/x/agent-fleet/instances/tmpi"),
        ]
        .into_iter()
        .map(|(n, d)| (n.to_string(), d.to_string()))
        .collect();
        // `HOME`, not `XDG_DATA_HOME`, puts the data root under /tmp on every platform:
        // the XDG spell is Linux-only.
        let envs = |pid: u32, k: &str| match pid {
            601 => match k {
                "XDG_DATA_HOME" => Some("/tmp/t1".into()),
                "HOME" => Some("/tmp/t1".into()),
                _ => None,
            },
            // Isolated by XDG_DATA_HOME alone: a Linux spelling, which macOS ignores.
            603 => match k {
                "AGENT_FLEET_INSTANCE" => Some("throw".into()),
                "XDG_DATA_HOME" => Some("/tmp/h3".into()),
                "HOME" => Some("/u".into()),
                _ => None,
            },
            604 => match k {
                "AGENT_FLEET_HOME" => Some("/data/agent-fleet".into()),
                _ => None,
            },
            // A throwaway name on a data dir a registered instance owns.
            606 => match k {
                "AGENT_FLEET_HOME" => Some("/tmp/x/agent-fleet/instances/tmpi".into()),
                _ => None,
            },
            // An environment whose HOME cannot spell a home.
            607 => match k {
                "HOME" => Some("u".into()),
                _ => None,
            },
            // A data dir nowhere disposable: no evidence of a test.
            608 => match k {
                "XDG_DATA_HOME" => Some("/srv".into()),
                "HOME" => Some("/srv".into()),
                _ => None,
            },
            // A throwaway fleet home (`AGENT_FLEET_HOME` under a temp root) is a test too.
            609 => match k {
                "AGENT_FLEET_HOME" => Some("/tmp/h9".into()),
                _ => None,
            },
            // A registered name on a throwaway dir: only the name refuses it.
            610 => match k {
                "HOME" => Some("/tmp/a1".into()),
                _ => None,
            },
            // On Linux XDG_DATA_HOME, not HOME, spells the data dir: here a real one.
            611 => match k {
                "XDG_DATA_HOME" => Some("/srv".into()),
                "HOME" => Some("/tmp/e1".into()),
                _ => None,
            },
            _ => None,
        };
        let grounds: Vec<String> = vec!["/tmp".into(), "/w".into()];
        let test = |pid: u32| {
            let p = t.get(&pid).unwrap();
            test_daemon(
                &p.name,
                p.args.as_deref(),
                &registered,
                &|k| envs(pid, k),
                &grounds,
                &[],
            )
        };
        // A throwaway instance on a throwaway data root: a test hub (601), named only in
        // its environment a test host (603), and a throwaway `AGENT_FLEET_HOME` (609).
        // On macOS 603's XDG_DATA_HOME spells nothing: its data dir is the real platform
        // base's, and it stays refused (fails closed); 611's HOME is what macOS reads.
        assert!(test(601));
        assert_eq!(test(603), !cfg!(target_os = "macos"));
        assert!(test(609));
        assert_eq!(test(611), cfg!(target_os = "macos"));
        // The default instance's own hub, a dir a registered instance owns, an environment
        // that spells no home and a dir under no temp root or held tree: daemons still.
        assert!(!test(602));
        assert!(!test(604));
        assert!(!test(605));
        assert!(!test(606));
        assert!(!test(607));
        assert!(!test(608));
        assert!(!test(610));
        let homes = Homes {
            mine: Some("/w".into()),
            ..Homes::default()
        };
        let cwd = |p: u32| match p {
            601 | 603 => Some("/w".to_string()),
            _ => None,
        };
        assert_eq!(
            judge_in(&t, ME, 601, |_| false, &homes, &cwd, &test),
            Ok(())
        );
        assert_eq!(
            judge_in(&t, ME, 603, |_| false, &homes, &cwd, &test).is_ok(),
            !cfg!(target_os = "macos")
        );
        for pid in [602, 604, 605, 606, 607, 608, 610] {
            let why = judge_in(&t, ME, pid, |_| false, &homes, &cwd, &test).unwrap_err();
            assert!(why.contains("agent-fleet daemon"), "{pid}: {why}");
        }
        // In a worktree recorded for another agent the test hub is still refused.
        let homes = Homes {
            mine: Some("/w".into()),
            others: vec!["/o".into()],
            ..Homes::default()
        };
        let cwd = |_: u32| Some("/o/x".to_string());
        let why = judge_in(&t, ME, 601, |_| false, &homes, &cwd, &test).unwrap_err();
        assert!(why.contains("another agent"), "{why}");
        // And the watch and the sweep still never signal one.
        assert!(never_killable(&t, 601).is_some());
    }

    /// #2033: what `kill` asks of an orphaned hub in the caller's scratchpad lets it go, and
    /// without that it is a daemon.
    #[test]
    fn admitting_a_scratchpad_hub_is_what_lets_it_be_killed() {
        let pads = ["/nx/s/1/scratchpad".to_string()];
        let args = "agent-fleet hub --db /nx/s/1/scratchpad/hub.db --listen 127.0.0.1:7791 \
                    --token-file /nx/s/1/scratchpad/token";
        let proc = |ppid, name: &str, args: Option<&str>| Proc {
            ppid,
            name: name.into(),
            args: args.map(Into::into),
            service: None,
        };
        let t: Table = [
            (10, proc(1, agents()[0], None)),
            (11, proc(10, "agent-fleet", Some("agent-fleet kill 20"))),
            (20, proc(1, "agent-fleet", Some(args))),
        ]
        .into();
        let mut homes = Homes::default();
        let mut is_test = HashMap::new();
        let judge = |homes: &Homes, is_test: &HashMap<u32, bool>| {
            let cwd = |_: u32| Some("/nx/s/1/scratchpad".to_string());
            let test = |pid| is_test.get(&pid).copied().unwrap_or(false);
            judge_in(&t, 11, 20, |_| false, homes, &cwd, &test)
        };
        assert!(judge(&homes, &is_test).unwrap_err().contains("daemon"));
        let said =
            admit_scratchpad_hubs(&t, &[20], &pads, &[], &[], &mut homes.marked, &mut is_test);
        assert_eq!(said[&20], Ok(()));
        assert_eq!(judge(&homes, &is_test), Ok(()));
    }

    /// #2033: a hub on a database and a token in the caller's session scratchpad is its own
    /// throwaway; one condition failing names itself.
    #[test]
    fn a_hub_in_the_callers_scratchpad_is_its_throwaway() {
        let pads = ["/nx/s/1/scratchpad".to_string()];
        let registered = [("default".to_string(), "/nx/data".to_string())];
        let hub = |db: &str, token: &str| {
            format!("agent-fleet hub --db {db} --listen 127.0.0.1:7791 --token-file {token}")
        };
        let mine = hub("/nx/s/1/scratchpad/a/hub.db", "/nx/s/1/scratchpad/token");
        let why = |args: &str, clients: &[&str]| {
            let clients: Vec<String> = clients.iter().map(|c| c.to_string()).collect();
            scratchpad_hub(args, &pads, &registered, &clients).err()
        };
        assert_eq!(why(&mine, &["http://127.0.0.1:7710"]), None);
        let talked = why(&mine, &["http://h:1,http://127.0.0.1:7791/"]).unwrap();
        assert!(talked.contains("an agent talks to it"), "{talked}");
        let two = format!("{mine} --listen=127.0.0.1:7792");
        for port in [7791, 7792] {
            let talked = why(&two, &[&format!("http://127.0.0.1:{port}")]);
            assert!(talked.unwrap().contains("an agent talks to it"), "{port}");
        }
        let real = [("default".to_string(), "/nx/s/1/scratchpad/real".to_string())];
        let theirs = hub("/nx/s/1/scratchpad/real/hub.db", "/nx/s/1/scratchpad/token");
        let no = scratchpad_hub(&theirs, &pads, &real, &[]).unwrap_err();
        assert!(no.contains("--db is instance default's"), "{no}");
        let db = hub("/nx/s/2/scratchpad/hub.db", "/nx/s/1/scratchpad/token");
        assert!(why(&db, &[]).unwrap().contains("--db is not in"));
        let token = hub("/nx/s/1/scratchpad/hub.db", "/nx/data/token");
        assert!(why(&token, &[]).unwrap().contains("--token-file is not in"));
        assert!(
            why("agent-fleet hub", &[])
                .unwrap()
                .contains("no absolute --db")
        );
    }

    /// #800: a hub on its own `--db` inside a per-agent ground is that agent's throwaway even
    /// when its data dir is the default's; a db outside every ground or inside a registered
    /// data dir, a relative db, and the instance's own hub stay refused.
    #[test]
    fn a_hub_on_a_db_in_the_callers_ground_is_a_test_daemon() {
        let registered = vec![("default".to_string(), "/srv/af".to_string())];
        let env = |k: &str| (k == "AGENT_FLEET_HOME").then(|| "/srv/af".to_string());
        let own = vec!["/cache/dv-1".to_string()];
        let test =
            |args: &str| test_daemon("agent-fleet", Some(args), &registered, &env, &[], &own);
        assert!(test(
            "agent-fleet hub --db /cache/dv-1/bench/hub.db --listen 127.0.0.1:8871"
        ));
        assert!(test("agent-fleet hub --db=/cache/dv-1/bench/hub.db"));
        assert!(!test("agent-fleet hub"));
        assert!(!test("agent-fleet hub --db /cache/dv-2/hub.db"));
        assert!(!test("agent-fleet hub --db bench/hub.db"));
        assert!(!test("agent-fleet host --db /cache/dv-1/hub.db"));
        let inside = vec![("default".to_string(), "/cache/dv-1".to_string())];
        assert!(!test_daemon(
            "agent-fleet",
            Some("agent-fleet hub --db /cache/dv-1/hub.db"),
            &inside,
            &env,
            &[],
            &own
        ));
    }

    /// #840: the proof reads real paths. A temp path that is a symlink to a registered dir
    /// is that dir, and a real `instances/<name>` tree under the daemon's own data root
    /// refuses a daemon on that name, though the caller's list never saw it.
    #[test]
    fn a_test_daemon_proof_resolves_links_and_reads_its_own_root() {
        let t = tempfile::Builder::new()
            .prefix("af-proof-")
            .tempdir_in("/tmp")
            .unwrap();
        let root = t.path();
        let real = root.join("platform");
        std::fs::create_dir(&real).unwrap();
        let link = root.join("link");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        let own = root.join("own");
        std::fs::create_dir_all(own.join("instances/bench")).unwrap();
        let registered = vec![(
            "default".to_string(),
            crate::scan::real(&real.to_string_lossy()),
        )];
        // Lexical and resolved: on macOS /tmp is /private/tmp.
        let grounds = vec!["/tmp".to_string(), crate::scan::real("/tmp")];
        let test = |home: &Path| {
            let home = home.to_string_lossy().to_string();
            test_daemon(
                "agent-fleet",
                Some("agent-fleet --instance bench hub"),
                &registered,
                &|k| (k == "AGENT_FLEET_HOME").then(|| home.clone()),
                &grounds,
                &[],
            )
        };
        // A plain throwaway fleet home is a test daemon; the link to the registered dir,
        // and the root that holds a real `bench`, are not.
        assert!(test(&root.join("plain")));
        assert!(!test(&link));
        assert!(!test(&own));
    }

    /// #840: a relative data root resolves against the daemon's own cwd, which `kill` cannot
    /// read: it proves no dir at all, whatever `kill`'s own cwd would make of it.
    #[test]
    fn a_relative_data_root_proves_no_dir() {
        for (k, v) in [
            ("HOME", "u"),
            ("AGENT_FLEET_HOME", "fleet"),
            ("XDG_DATA_HOME", "data"),
        ] {
            let env = |q: &str| (q == k).then(|| v.to_string());
            assert_eq!(data_dir_of(&env, "bench"), None, "{k}={v}");
        }
        // A relative XDG_DATA_HOME falls back to an absolute HOME, as `directories` does.
        let env = |q: &str| match q {
            "XDG_DATA_HOME" => Some("data".into()),
            "HOME" => Some("/h".into()),
            _ => None,
        };
        assert!(data_dir_of(&env, "bench").is_some_and(|(b, _)| b.starts_with("/h")));
    }

    /// #840: `$TMPDIR` is a ground only strictly inside a fixed temp root or the fleet's
    /// scratch root; a fixed root itself, `/`, a dir elsewhere in a home (where the platform
    /// data dir lives) and a shared dir are not.
    #[test]
    fn a_tmpdir_is_a_ground_only_inside_disposable_space() {
        let t = tempfile::Builder::new()
            .prefix("af-roots-")
            .tempdir_in("/tmp")
            .unwrap();
        let fixed: Vec<String> = ["/tmp", "/var/tmp", "/var/folders"]
            .into_iter()
            .map(crate::scan::real)
            .collect();
        let extra = |tmp: &str, scratch: Option<&str>| {
            let mut out = temp_roots_in(Path::new(tmp), scratch.map(Path::new));
            assert_eq!(out[..3], fixed[..], "{tmp}");
            out.drain(..3);
            out
        };
        // Strictly inside a fixed root (resolved: on macOS /tmp is /private/tmp).
        let inside = t.path().to_string_lossy().to_string();
        assert_eq!(extra(&inside, None), [crate::scan::real(&inside)]);
        // Strictly inside the scratch root (paths that do not exist resolve as given).
        let scratch = "/af-none/u/.cache/agent-fleet/tmp";
        let agent = "/af-none/u/.cache/agent-fleet/tmp/s/a";
        assert_eq!(extra(agent, Some(scratch)), [agent]);
        // A fixed root or the scratch root itself, `/`, a shared dir, and a dir elsewhere
        // in the home — `.local` holds the platform data dir — are no ground.
        for tmp in [
            "/tmp",
            "/",
            "/srv",
            scratch,
            "/af-none/u/.local",
            "/af-none/u",
        ] {
            assert!(extra(tmp, Some(scratch)).is_empty(), "{tmp}");
        }
        assert!(extra(agent, None).is_empty());
    }

    /// #840: a lead's anywhere-in-an-unclaimed-tree orphan rule never applies to a test
    /// daemon — only a worktree the caller owns or holds makes it the caller's.
    #[test]
    fn a_lead_cannot_take_a_test_daemon_outside_its_own_tree() {
        let mut t = fleet();
        t.insert(
            601,
            Proc {
                ppid: 1,
                name: "agent-fleet".into(),
                args: Some("agent-fleet --instance bench hub".into()),
                service: None,
            },
        );
        let registered: Vec<(String, String)> =
            vec![("default".into(), "/data/agent-fleet".into())];
        // `HOME` must root the data dir under /tmp: the XDG spell is Linux-only.
        let envs = |_: u32, k: &str| match k {
            "XDG_DATA_HOME" => Some("/tmp/t1".into()),
            "HOME" => Some("/tmp/t1".into()),
            _ => None,
        };
        let grounds: Vec<String> = vec!["/tmp".into()];
        let test = |pid: u32| {
            let p = t.get(&pid).unwrap();
            test_daemon(
                &p.name,
                p.args.as_deref(),
                &registered,
                &|k| envs(pid, k),
                &grounds,
                &[],
            )
        };
        assert!(test(601));
        let homes = Homes {
            mine: Some("/w".into()),
            level: Some(Level::DomainLead),
            ..Homes::default()
        };
        // A stray cwd far outside the lead's tree: for anything else the lead rule allows
        // it; a test daemon stays refused.
        let cwd = |_: u32| Some("/elsewhere".to_string());
        let why = judge_in(&t, ME, 601, |_| false, &homes, &cwd, &test).unwrap_err();
        assert!(!why.is_empty(), "{why}");
        // Nor does a doctor orphan proof, which covers any unowned tree, widen it.
        assert!(judge_in(&t, ME, 601, |_| true, &homes, &cwd, &test).is_err());
        let cwd = |_: u32| Some("/w".to_string());
        assert_eq!(
            judge_in(&t, ME, 601, |_| false, &homes, &cwd, &test),
            Ok(())
        );
    }

    #[test]
    fn agents_panes_the_multiplexer_and_daemons_are_refused() {
        let t = fleet();
        for (pid, what) in [
            (100, "your own ancestor"),
            (101, "your own ancestor"),
            (500, "multiplexer"),
            (501, "pane's shell"),
            (201, "pane's shell"),
            (202, "an agent"),
            (301, "daemon"),
            (1, "system"),
            (ME, "this command"),
        ] {
            let why = judge(&t, ME, pid, |_| true).unwrap_err();
            assert!(why.contains(what), "{pid}: {why}");
        }
    }

    #[test]
    fn an_ancestor_of_an_agent_is_refused_even_when_it_is_no_ancestor_of_yours() {
        let mut t = fleet();
        // A wrapper script that started another agent: killing it takes the agent down too.
        t.insert(
            400,
            Proc {
                ppid: 1,
                name: "run-agent.sh".into(),
                args: None,
                service: None,
            },
        );
        t.insert(
            401,
            Proc {
                ppid: 400,
                name: "claude".into(),
                args: None,
                service: None,
            },
        );
        let why = judge(&t, ME, 400, |_| true).unwrap_err();
        assert!(why.contains("ancestor of an agent 401"), "{why}");
        t.get_mut(&401).unwrap().name = "agy".into();
        let why = judge(&t, ME, 400, |_| true).unwrap_err();
        assert!(why.contains("ancestor of an agent 401"), "agy: {why}");
    }

    #[test]
    fn a_service_managers_process_is_refused_but_not_what_it_started() {
        let mut t = fleet();
        // 600: a unit's member pid — refused outright, a proof or hung report or not.
        // 601: its child, out of the unit (a scope leaf, or no launchd row of its own):
        // no service protects it; only the ordinary rules do.
        for (pid, ppid, unit) in [(600, 1, Some("x.service")), (601, 600, None)] {
            t.insert(
                pid,
                Proc {
                    ppid,
                    name: "svc".into(),
                    args: None,
                    service: unit.map(str::to_string),
                },
            );
        }
        let why = judge(&t, ME, 600, |_| true).unwrap_err();
        assert!(why.contains("service-managed by x.service"), "{why}");
        assert_eq!(
            judge(&t, ME, 601, |_| true),
            Ok(()),
            "the child is provable and killable: no service protects it"
        );
        let why = judge(&t, ME, 601, |_| false).unwrap_err();
        assert!(!why.contains("service-managed"), "{why}");
    }

    #[test]
    fn your_own_processes_pass_and_other_agents_and_strangers_do_not() {
        let t = fleet();
        assert_eq!(judge(&t, ME, 106, |_| false), Ok(()));
        assert_eq!(judge(&t, ME, 107, |_| false), Ok(()));
        let other = judge(&t, ME, 203, |foreign| !foreign).unwrap_err();
        assert_eq!(
            judge(&t, ME, 203, |foreign| foreign),
            Ok(()),
            "a hung report is proof inside another agent's tree"
        );
        assert!(
            other.contains("another agent's process tree: devin-cli 202"),
            "{other}"
        );
        assert!(
            judge(&t, ME, 300, |_| false)
                .unwrap_err()
                .contains("not yours")
        );
        assert_eq!(judge(&t, ME, 300, |_| true), Ok(()), "a proved orphan");
        assert!(
            judge(&t, ME, 999, |_| true)
                .unwrap_err()
                .contains("no such process")
        );
    }

    #[test]
    fn a_command_is_the_tool_shell_an_agent_runs_it_in() {
        let t = fleet();
        assert_eq!(
            command_of(&t, 105),
            Some(103),
            "under bash under the tool shell"
        );
        assert_eq!(
            command_of(&t, 107),
            Some(106),
            "under the agent's node child"
        );
        assert_eq!(command_of(&t, 203), Some(203), "a direct child of an agent");
        assert_eq!(command_of(&t, 300), None, "no agent above");
    }

    fn mine() -> Homes {
        Homes {
            mine: Some("/w/mine".into()),
            others: vec!["/w/other".into()],
            held: vec![],
            sessions: vec![],
            marked: Default::default(),
            level: None,
            ..Homes::default()
        }
    }

    #[test]
    fn homes_real_matches_a_symlinked_tree_path_to_a_process_cwd() {
        // #360: a tree stored through a symlink and a cwd as the OS reports it spell the same
        // place differently; unresolved, `home_in` finds no tree and the main-checkout and
        // home rules never fire.
        let dir = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(dir.path()).unwrap();
        let main = root.join("main");
        std::fs::create_dir(&main).unwrap();
        let wt = root.join("wt");
        std::fs::create_dir(&wt).unwrap();
        let link = root.join("link");
        std::os::unix::fs::symlink(&root, &link).unwrap();
        let spelt = |p: &std::path::Path| p.to_string_lossy().into_owned();
        // The trees as stored: through the symlink. `main` is its own repository's checkout.
        let trees = [
            (spelt(&link.join("main")), spelt(&link.join("main"))),
            (spelt(&link.join("wt")), spelt(&link.join("repo"))),
        ];
        let cwd = |p: &std::path::Path| Some(spelt(&p.join("sub")));
        let agents = [
            ("a:me".to_string(), cwd(&wt), false),
            ("a:hand".to_string(), cwd(&main), false),
        ];
        let h = homes_real("a:me", &agents, &trees);
        assert_eq!(
            h.mine.as_deref(),
            Some(spelt(&wt)).as_deref(),
            "the caller's own tree resolves through the symlinked spelling"
        );
        assert!(
            h.others.is_empty(),
            "a hand-started agent first seen in a main checkout claims nothing, \
             even spelled through a symlink: {:?}",
            h.others
        );
    }

    #[test]
    fn homes_come_from_the_assigned_worktrees_not_from_where_the_caller_stands() {
        let ag = |id: &str, c: &str| (id.to_string(), Some(c.to_string()), false);
        let wts: Vec<String> = ["/w/mine", "/w/other", "/w"].map(String::from).into();
        let agents = [
            ag("a:me", "/w/mine/web"),
            ag("a:you", "/w/other"),
            ("a:blank".into(), None, false),
        ];
        assert_eq!(
            homes("a:me", &agents, &wts, &[]),
            Homes {
                mine: Some("/w/mine".into()),
                others: vec!["/w/other".into()],
                held: vec![],
                sessions: vec![],
                marked: Default::default(),
                proven: Default::default(),
                level: None,
                trees: wts.clone(),
                mains: vec![],
                claims: Default::default(),
            },
            "the longest recorded worktree holds the cwd"
        );
        assert_eq!(
            homes("a:blank", &agents, &wts, &[]).mine,
            None,
            "no cwd recorded"
        );
        assert_eq!(
            homes("a:ghost", &agents, &wts, &[]).mine,
            None,
            "not an agent here"
        );
        assert_eq!(
            homes("a:me", &agents, &[], &[]).mine,
            None,
            "no worktree recorded"
        );
    }

    #[test]
    fn an_assigned_path_outside_known_trees_still_counts_for_other_agents() {
        let agents = [(
            "a:you".to_string(),
            Some("/fresh/checkout".to_string()),
            false,
        )];
        let h = homes("a:me", &agents, &[], &[]);
        assert_eq!(h.others, vec!["/fresh/checkout".to_string()]);
        assert_eq!(
            h.mine, None,
            "the caller's own root still fails closed without a known tree"
        );
    }

    #[test]
    fn the_tree_owner_is_the_deepest_assigned_worktree() {
        let a = |id: &str, t: Option<&str>| (id.to_string(), t.map(str::to_string));
        let trees: Vec<String> = ["/w/mine", "/w/mine/sub", "/other"]
            .map(String::from)
            .into();
        let assigned = vec![
            a("agent:h/s/a", Some("/w/mine")),
            a("agent:h/s/b", Some("/w/mine/sub")),
            a("agent:h/s/c", None),
            a("agent:h/s/d", Some("/other")),
        ];
        let owner = |at: &str| tree_owner(&assigned, &trees, &[], at);
        assert_eq!(owner("/w/mine").as_deref(), Some("agent:h/s/a"));
        assert_eq!(
            owner("/w/mine/sub/dir").as_deref(),
            Some("agent:h/s/b"),
            "the deepest holding tree owns it"
        );
        assert_eq!(owner("/other/x").as_deref(), Some("agent:h/s/d"));
        assert_eq!(owner("/elsewhere"), None);
        assert_eq!(owner("/w/mine2"), None, "a prefix is not inside");
        // a hand-started agent's first-seen cwd resolves to the tree that holds it
        let assigned = vec![a("agent:h/s/a", Some("/w/mine/web"))];
        let owner = |at: &str| tree_owner(&assigned, &trees, &[], at);
        assert_eq!(owner("/w/mine").as_deref(), Some("agent:h/s/a"));
        assert_eq!(owner("/w/mine/srv").as_deref(), Some("agent:h/s/a"));
        // and when no known tree holds it, the recorded path still attributes
        assert_eq!(owner("/w/mine/web/x").as_deref(), Some("agent:h/s/a"));
        let assigned = vec![a("agent:h/s/a", Some("/elsewhere/run"))];
        assert_eq!(
            tree_owner(&assigned, &trees, &[], "/elsewhere/run/x").as_deref(),
            Some("agent:h/s/a")
        );
        assert_eq!(tree_owner(&assigned, &trees, &[], "/elsewhere"), None);
    }

    /// #3083: a tree two agents have names nobody, whichever id sorts last, and a main checkout
    /// nobody even with one.
    #[test]
    fn a_shared_tree_and_a_main_checkout_name_nobody() {
        let a = |id: &str, t: &str| (id.to_string(), Some(t.to_string()));
        let trees: Vec<String> = ["/r", "/r/.wt/x", "/w"].map(String::from).into();
        let mains = vec!["/r".to_string()];
        let owner = |assigned: &[(String, Option<String>)], at: &str| {
            tree_owner(assigned, &trees, &mains, at)
        };
        for (one, two) in [("a:1", "a:2"), ("a:2", "a:1")] {
            assert_eq!(owner(&[a(one, "/w"), a(two, "/w/sub")], "/w/x"), None);
        }
        assert_eq!(owner(&[a("a:1", "/w")], "/w/x").as_deref(), Some("a:1"));
        assert_eq!(owner(&[a("a:1", "/r")], "/r/x"), None, "a main checkout");
        let nested = [a("a:1", "/r"), a("a:2", "/r/.wt/x")];
        assert_eq!(owner(&nested, "/r/.wt/x/src").as_deref(), Some("a:2"));
    }

    /// #3083: whose a mark is, for the agent that asks: `keep` and `kill` both take it from here.
    #[test]
    fn a_claim_is_by_the_name_the_marked_agent_has_now() {
        use crate::scan::Whose;
        let mut s = crate::state::State::default();
        let (me, other) = ("agent:h/s/me", "agent:h/s/other");
        for id in [me, other] {
            let host = crate::event::Actor {
                kind: crate::event::ActorKind::Host,
                id: "host:h".into(),
            };
            let up = crate::event::Known::AgentUp(crate::event::AgentUp {
                agent: id.into(),
                host: "h".into(),
                kind: None,
                state: crate::event::AgentState::Idle,
                pane: None,
            });
            s.apply(&crate::event::Envelope::new(host, "s", up).into_event());
        }
        s.successors.insert("agent:h/s/before".into(), me.into());
        s.renamed.insert("agent:h/s/old-name".into(), me.into());
        let of = |who: &str, id: &str| Claim::of(&s, who, Whose::Agent(id.into()));
        // Each case: the mark, its claim for me and for the other lead, and the owner of a keep.
        for (mark, mine, theirs, owner) in [
            (me, Claim::Mine, Claim::Other(me.into()), Some(me)),
            (other, Claim::Other(other.into()), Claim::Mine, Some(other)),
            (
                "agent:h/s/before",
                Claim::Mine,
                Claim::Other(me.into()),
                Some(me),
            ),
            (
                "agent:h/s/old-name",
                Claim::Mine,
                Claim::Other(me.into()),
                Some(me),
            ),
            ("agent:h/s/gone", Claim::Gone, Claim::Gone, None),
        ] {
            assert_eq!(of(me, mark), mine, "{mark}");
            assert_eq!(of(other, mark), theirs, "{mark}");
            assert_eq!(of(me, mark).owner(me).as_deref(), owner, "{mark}");
            assert_eq!(of(other, mark).owner(other).as_deref(), owner, "{mark}");
        }
        for (whose, claim) in [
            (Whose::Nobody, Claim::Unmarked),
            (Whose::Unread, Claim::Unread),
        ] {
            let got = Claim::of(&s, me, whose);
            assert_eq!(got.owner(me), None);
            assert_eq!(got, claim);
        }
    }

    /// #3083: two leads at home in one main checkout. A mark says whose an orphan there is;
    /// with none, or one that cannot be read, no agent ends it, a lead neither, also when one
    /// agent alone lives there.
    #[test]
    fn an_orphan_in_a_main_checkout_is_ended_only_by_its_mark() {
        let wts: Vec<String> = ["/r", "/w/one"].map(String::from).into();
        let mains = vec!["/r".to_string()];
        let mut t = fleet();
        for pid in [700, 701] {
            t.insert(
                pid,
                Proc {
                    ppid: 1,
                    name: "sh".into(),
                    args: None,
                    service: None,
                },
            );
        }
        let cwd = |p: u32| Some(if p == 700 { "/r/gate" } else { "/w/one" }.to_string());
        let at_home = |id: &str| (id.to_string(), Some("/r".to_string()), true);
        for agents in [vec!["a:1", "a:2"], vec!["a:2", "a:1"], vec!["a:1"]] {
            let agents: Vec<_> = agents.into_iter().map(at_home).collect();
            for level in [None, Some(Level::DomainLead), Some(Level::RootCoordinator)] {
                let go = |claim: Option<Claim>| {
                    let mut h = homes("a:1", &agents, &wts, &mains);
                    h.level = level;
                    h.claims.extend(claim.map(|c| (700, c)));
                    judge_in(&t, ME, 700, |_| false, &h, &cwd, &|_| false)
                };
                assert_eq!(go(Some(Claim::Mine)), Ok(()));
                assert_eq!(go(Some(Claim::Gone)), Ok(()), "a gone agent's leftover");
                let other = go(Some(Claim::Other("a:2".into()))).unwrap_err();
                assert!(other.contains("belongs to a:2 by its mark"), "{other}");
                for none in [None, Some(Claim::Unmarked)] {
                    let why = go(none).unwrap_err();
                    assert!(why.contains("carries no agent's mark"), "{why}");
                    assert!(why.contains("A person can end it"), "{why}");
                }
                let unread = go(Some(Claim::Unread)).unwrap_err();
                assert!(unread.contains("cannot be read"), "{unread}");
            }
        }
        // The same in a linked worktree that two agents have, in either order.
        for agents in [["a:1", "a:2"], ["a:2", "a:1"]] {
            let agents = agents.map(|id| (id.to_string(), Some("/w/one".to_string()), false));
            let go = |agents: &[_], claim| {
                let mut h = homes("a:1", agents, &wts, &mains);
                h.claims.insert(701, claim);
                judge_in(&t, ME, 701, |_| false, &h, &cwd, &|_| false)
            };
            assert_eq!(go(&agents, Claim::Mine), Ok(()));
            assert_eq!(go(&agents, Claim::Gone), Ok(()));
            assert!(go(&agents, Claim::Other("a:2".into())).is_err());
            for claim in [Claim::Unmarked, Claim::Unread] {
                let why = go(&agents, claim).unwrap_err();
                assert!(
                    why.contains("another agent has the worktree /w/one too"),
                    "{why}"
                );
                assert!(!why.contains("main checkout"), "{why}");
            }
            // Held by its record or name too: the other agent's tree still wins.
            let mut h = homes("a:1", &agents, &wts, &mains);
            h.held = vec!["/w/one".into()];
            assert!(judge_in(&t, ME, 701, |_| false, &h, &cwd, &|_| false).is_err());
        }
        // A mark gives no right by itself: a caller at home elsewhere, and no lead.
        let mut h = homes(
            "a:3",
            &[("a:3".into(), Some("/w/one".into()), false)],
            &wts,
            &mains,
        );
        h.claims.insert(700, Claim::Mine);
        assert!(judge_in(&t, ME, 700, |_| false, &h, &cwd, &|_| false).is_err());
        // In a linked worktree the folder stands, but for what another agent marked.
        let one = |claim| {
            let mut h = h.clone();
            h.claims.insert(701, claim);
            judge_in(&t, ME, 701, |_| false, &h, &cwd, &|_| false)
        };
        assert_eq!(one(Claim::Unmarked), Ok(()));
        assert_eq!(one(Claim::Unread), Ok(()));
        assert!(one(Claim::Other("a:1".into())).is_err());
    }

    #[test]
    fn a_main_checkout_is_never_the_callers_root() {
        let ag = |id: &str, c: &str| (id.to_string(), Some(c.to_string()), false);
        // `/r` and `/s` are main checkouts (path == repo); `/r-wt/*` are linked worktrees of `/r`.
        let wts: Vec<String> = ["/r", "/s", "/r-wt/hand", "/r-wt/spawned"]
            .map(String::from)
            .into();
        let mains: Vec<String> = ["/r", "/s"].map(String::from).into();
        let agents = [
            ag("a:main", "/r/web"),         // hand-started, first seen in a main checkout
            ag("a:hand", "/r-wt/hand/web"), // hand-started, first seen in a linked worktree
            ag("a:spawned", "/r-wt/spawned"), // spawn result names a linked worktree
            ag("a:spawned-main", "/s"),     // spawn result names a main checkout
        ];
        let h = |me| homes(me, &agents, &wts, &mains);
        assert_eq!(h("a:main").mine, None, "first seen in a main checkout");
        assert_eq!(h("a:hand").mine.as_deref(), Some("/r-wt/hand"));
        assert_eq!(h("a:spawned").mine.as_deref(), Some("/r-wt/spawned"));
        assert_eq!(
            h("a:spawned-main").mine,
            None,
            "spawned into a main checkout"
        );
        assert!(
            !h("a:hand").others.contains(&"/r".to_string()),
            "a hand-started agent's first cwd does not claim a main checkout (#358)"
        );
        assert!(
            !h("a:hand").others.contains(&"/s".to_string()),
            "a spawn into a main checkout without --in-place claims nothing there"
        );

        let mut t = fleet();
        t.insert(
            700,
            Proc {
                ppid: 1,
                name: "bun".into(),
                args: None,
                service: None,
            },
        );
        t.insert(
            701,
            Proc {
                ppid: 1,
                name: "bun".into(),
                args: None,
                service: None,
            },
        );
        let cwd = |p: u32| match p {
            700 => Some("/r/web".to_string()),
            _ => Some("/r-wt/hand/web".to_string()),
        };
        let go = |pid, me| judge_in(&t, ME, pid, |_| false, &h(me), &cwd, &|_| false);
        let main = go(700, "a:main").unwrap_err();
        assert!(main.contains("in the main checkout /r"), "{main}");
        assert!(go(700, "a:hand").is_err(), "not in the caller's worktree");
        assert_eq!(go(701, "a:hand"), Ok(()), "a linked worktree still works");
    }

    #[test]
    fn an_in_place_agents_main_checkout_is_its_home() {
        let ag =
            |id: &str, c: &str, in_place: bool| (id.to_string(), Some(c.to_string()), in_place);
        let wts: Vec<String> = ["/repo/main", "/repo/other"].map(String::from).into();
        let mains: Vec<String> = ["/repo/main"].map(String::from).into();
        let agents = [
            ag("a:in-place", "/repo/main", true),
            ag("a:main", "/repo/main", false),
            ag("a:other", "/repo/other", false),
        ];
        let h = |me| homes(me, &agents, &wts, &mains);
        assert_eq!(h("a:in-place").mine.as_deref(), Some("/repo/main"));
        assert_eq!(
            h("a:main").mine,
            None,
            "a spawn into main stays human ground"
        );

        let mut t = fleet();
        for pid in [700, 701] {
            t.insert(
                pid,
                Proc {
                    ppid: 1,
                    name: "make".into(),
                    args: None,
                    service: None,
                },
            );
        }
        let cwd = |p: u32| match p {
            700 => Some("/repo/main/gate".to_string()),
            701 => Some("/repo/other/gate".to_string()),
            _ => None,
        };
        let go = |pid, me| judge_in(&t, ME, pid, |_| false, &h(me), &cwd, &|_| false);
        // Its home, yet a person works there too: only what carries its mark (#3083).
        assert!(go(700, "a:in-place").is_err());
        let mut own = h("a:in-place");
        own.claims.insert(700, Claim::Mine);
        assert_eq!(
            judge_in(&t, ME, 700, |_| false, &own, &cwd, &|_| false),
            Ok(())
        );
        let other = go(701, "a:in-place").unwrap_err();
        assert!(other.contains("recorded for another agent"), "{other}");
    }

    #[test]
    fn a_main_checkout_is_another_agents_only_when_spawned_in_place() {
        let ag =
            |id: &str, c: &str, in_place: bool| (id.to_string(), Some(c.to_string()), in_place);
        let wts: Vec<String> = ["/repo", "/repo-wt/hand"].map(String::from).into();
        let mains: Vec<String> = ["/repo"].map(String::from).into();
        let others = |agents: &[(String, Option<String>, bool)]| {
            homes("a:lead", agents, &wts, &mains).others
        };
        assert!(
            others(&[ag("a:hand", "/repo/web", false)]).is_empty(),
            "a hand-started agent first seen in a main checkout claims nothing"
        );
        assert_eq!(
            others(&[ag("a:in-place", "/repo", true)]),
            vec!["/repo".to_string()],
            "a live --in-place agent still protects its checkout"
        );
        assert_eq!(
            others(&[ag("a:wt", "/repo-wt/hand/web", false)]),
            vec!["/repo-wt/hand".to_string()],
            "a hand-started agent first seen in a linked worktree still claims it"
        );

        // There a lead ends what a gone agent left, by its mark, and nothing unmarked (#3083).
        let mut t = fleet();
        t.insert(
            700,
            Proc {
                ppid: 1,
                name: "bun".into(),
                args: None,
                service: None,
            },
        );
        let cwd = |_: u32| Some("/repo/demo/backend".to_string());
        let mut h = homes("a:lead", &[ag("a:hand", "/repo/web", false)], &wts, &mains);
        h.level = Some(Level::RootCoordinator);
        assert!(judge_in(&t, ME, 700, |_| false, &h, &cwd, &|_| false).is_err());
        h.claims.insert(700, Claim::Gone);
        assert_eq!(
            judge_in(&t, ME, 700, |_| false, &h, &cwd, &|_| false),
            Ok(())
        );
    }

    /// #469: a pid `kill` marks as the caller's job (`Homes::marked`, from its own
    /// `AGENT_FLEET_JOB`) is killable though reparented with no known cwd; never in a person's
    /// session, never under another agent.
    #[test]
    fn a_marked_job_is_killable_but_not_in_a_session_or_another_agents_tree() {
        let mut t = fleet();
        for (pid, ppid, name) in [
            (700, 1, "brain"),
            (600, 1, "-bash"),
            (601, 600, "brain"),
            (702, 202, "brain"),
        ] {
            t.insert(
                pid,
                Proc {
                    ppid,
                    name: name.into(),
                    args: None,
                    service: None,
                },
            );
        }
        let cwd = |_: u32| None;
        let unmarked = Homes {
            sessions: vec![600],
            ..Homes::default()
        };
        let why = judge_in(&t, ME, 700, |_| false, &unmarked, &cwd, &|_| false).unwrap_err();
        assert!(why.contains("working directory is unknown"), "{why}");
        let h = Homes {
            marked: [700, 601, 702].into(),
            ..unmarked
        };
        assert_eq!(
            judge_in(&t, ME, 700, |_| false, &h, &cwd, &|_| false),
            Ok(())
        );
        assert!(
            judge_in(&t, ME, 601, |_| false, &h, &cwd, &|_| false).is_err(),
            "a person's session"
        );
        let why = judge_in(&t, ME, 702, |_| false, &h, &cwd, &|_| false).unwrap_err();
        assert!(why.contains("another agent"), "{why}");
    }

    /// #1589: what its database proves takes away the daemon refusal and gives the owner, no more.
    #[test]
    fn a_proven_hidden_host_is_killable_and_every_other_refusal_stands() {
        let mut t = fleet();
        let host = |ppid, service: Option<&str>| Proc {
            ppid,
            name: "agent-fleet".into(),
            args: Some("agent-fleet host".into()),
            service: service.map(Into::into),
        };
        t.insert(700, host(1, None));
        t.insert(701, host(1, Some("agent-fleet-host.service")));
        t.insert(702, host(202, None));
        t.insert(703, host(1, None));
        t.insert(704, host(600, None));
        t.insert(600, proc_named(1, "-bash"));
        let h = Homes {
            marked: [700, 701, 702, 704].into(),
            sessions: vec![600],
            ..Homes::default()
        };
        let judged = |pid| judge_in(&t, ME, pid, |_| false, &h, &|_| None, &|p| p != 703);
        assert_eq!(judged(700), Ok(()));
        assert!(judged(701).unwrap_err().contains("service-managed"));
        assert!(judged(702).unwrap_err().contains("another agent"));
        assert!(
            judged(703).unwrap_err().contains("agent-fleet daemon"),
            "unproven"
        );
        assert!(judged(704).is_err(), "a person's session");
    }

    #[test]
    fn a_refused_hidden_process_is_told_the_way_that_works() {
        let mut t = fleet();
        t.insert(700, proc_named(1, "server"));
        t.insert(701, proc_named(202, "server"));
        assert!(hidden_hint(&t, 700).unwrap().contains("run --detach"));
        assert_eq!(hidden_hint(&t, 701), None, "another agent's");
        let mut fleet = proc_named(1, "agent-fleet");
        fleet.args = Some("agent-fleet host".into());
        t.insert(702, fleet.clone());
        assert!(hidden_hint(&t, 702).unwrap().contains("AGENT_FLEET_HOME"));
        fleet.args = None;
        t.insert(703, fleet);
        assert_eq!(hidden_hint(&t, 703), None, "an unknown command");
        assert_eq!(hidden_hint(&t, 999), None, "gone");
        // #1440: the refusal of a hub or host names the way out, and only theirs.
        assert!(
            daemon_hint(&t, 702)
                .unwrap()
                .contains("./dev down --release")
        );
        for other in [700, 703, 999] {
            assert_eq!(daemon_hint(&t, other), None, "{other}");
        }
    }

    /// A multiplexer server standing in a tree is nobody's leftover, by each of its names and
    /// each way a folder makes an orphan the caller's: a tree it holds, its own worktree, and
    /// for a lead a tree nobody has. Nor is what runs in one.
    #[test]
    fn a_multiplexer_server_is_spared_wherever_it_stands() {
        let at = |_: u32| Some("/w/mine/web".to_string());
        let ways = [
            Homes {
                held: vec!["/w/mine".into()],
                ..Homes::default()
            },
            mine(),
            Homes {
                level: Some(Level::DomainLead),
                ..Homes::default()
            },
        ];
        for name in ["tmux", "tmux: server", "screen", "SCREEN", "zellij"] {
            let mut t = fleet();
            t.insert(700, proc_named(1, name));
            t.insert(701, proc_named(700, "vim"));
            t.insert(702, proc_named(1, "make"));
            for (way, homes) in ways.iter().enumerate() {
                let judged = |pid| judge_in(&t, ME, pid, |_| false, homes, &at, &|_| false);
                assert_eq!(judged(702), Ok(()), "{way}: any other orphan there");
                let why = judged(700).expect_err(&format!("{name}, way {way}"));
                assert!(why.contains("is a multiplexer server"), "{why}");
                let why = judged(701).expect_err(&format!("in {name}, way {way}"));
                assert!(why.contains("runs in the multiplexer server 700"), "{why}");
            }
            // Neither a mark nor a report of the watch or doctor makes a server the caller's.
            let marked = Homes {
                marked: [700, 701].into(),
                ..mine()
            };
            let judged = |homes: &Homes, pid, proof| {
                judge_in(&t, ME, pid, |_| proof, homes, &at, &|_| false)
            };
            for proof in [false, true] {
                assert!(judged(&marked, 700, proof).is_err(), "{name}: {proof}");
                assert_eq!(judged(&marked, 701, proof), Ok(()), "its own by its mark");
            }
            assert!(never_killable(&t, 700).is_some(), "{name}");
            // A test's own, proven whole (`standin`).
            let proven = Homes {
                proven: [700].into(),
                ..marked
            };
            assert_eq!(judged(&proven, 700, false), Ok(()), "{name}");
        }
    }

    /// A client is a multiplexer's process too, and as little the caller's; it is no server.
    #[test]
    fn a_multiplexer_client_is_spared_under_its_own_word() {
        let at = |_: u32| Some("/w/mine/web".to_string());
        let mut t = fleet();
        t.insert(700, proc_named(1, "tmux: client"));
        t.insert(701, proc_named(700, "vim"));
        let judged = |pid| judge_in(&t, ME, pid, |_| false, &mine(), &at, &|_| false);
        let whys = [
            judged(700).unwrap_err(),
            judged(701).unwrap_err(),
            never_killable(&t, 700).unwrap(),
        ];
        for why in whys {
            assert!(why.contains("multiplexer client"), "{why}");
            assert!(!why.contains("multiplexer server"), "{why}");
        }
    }

    fn proc_named(ppid: u32, name: &str) -> Proc {
        Proc {
            ppid,
            name: name.into(),
            args: None,
            service: None,
        }
    }

    #[test]
    fn a_lead_kills_an_orphan_in_an_unrecorded_checkout() {
        let mut t = fleet();
        for pid in [700, 701] {
            t.insert(
                pid,
                Proc {
                    ppid: 1,
                    name: "make".into(),
                    args: None,
                    service: None,
                },
            );
        }
        let cwd = |p: u32| match p {
            701 => Some("/checkout/other".to_string()),
            _ => Some("/checkout/unrecorded".to_string()),
        };
        for level in [Level::DomainLead, Level::RootCoordinator] {
            let homes = Homes {
                others: vec!["/checkout/other".into()],
                level: Some(level),
                ..Default::default()
            };
            assert_eq!(
                judge_in(&t, ME, 700, |_| false, &homes, &cwd, &|_| false),
                Ok(())
            );
            let other = judge_in(&t, ME, 701, |_| false, &homes, &cwd, &|_| false).unwrap_err();
            assert!(other.contains("recorded for another agent"), "{other}");
        }
        for level in [Level::Implementer, Level::ImplementationLead] {
            let homes = Homes {
                level: Some(level),
                ..Default::default()
            };
            let why = judge_in(&t, ME, 700, |_| false, &homes, &cwd, &|_| false).unwrap_err();
            assert!(why.contains("records no worktree"), "{level:?}: {why}");
        }
    }

    #[test]
    fn a_remote_job_started_over_ssh_is_yours_when_its_cwd_is_in_a_tree_you_hold() {
        // On another host: kill runs in one ssh session, the agent's job in an earlier one.
        let t = parse_ps(
            "1 0 /sbin/init
             10 1 sshd
             20 10 sshd
             21 20 bash
             22 21 agent-fleet
             30 10 sshd
             31 30 bash
             32 31 cargo
             40 10 sshd
             41 40 bash
             42 41 cargo",
        );
        let cwd = |p: u32| match p {
            32 => Some("/wt/repo/dv-1-check/sub".to_string()),
            42 => Some("/wt/repo/dv-2-check".to_string()),
            _ => None,
        };
        let homes = Homes {
            mine: None,
            others: vec![],
            held: vec!["/wt/repo/dv-1-check".into()],
            sessions: vec![51],
            ..Homes::default()
        };
        assert_eq!(
            judge_in(&t, 22, 32, |_| false, &homes, &cwd, &|_| false),
            Ok(())
        );
        assert_eq!(
            held_in(&homes, Some("/wt/repo/dv-1-check/sub")).as_deref(),
            Some("/wt/repo/dv-1-check")
        );
        let other = judge_in(&t, 22, 42, |_| false, &homes, &cwd, &|_| false).unwrap_err();
        assert!(other.contains("is not yours"), "{other}");
        // Another agent's recorded tree nested inside still wins.
        let nested = Homes {
            others: vec!["/wt/repo/dv-1-check/sub".into()],
            ..homes.clone()
        };
        assert!(judge_in(&t, 22, 32, |_| false, &nested, &cwd, &|_| false).is_err());
        // Another agent recorded at the very same tree wins too.
        let same = Homes {
            others: vec!["/wt/repo/dv-1-check".into()],
            ..nested.clone()
        };
        assert!(judge_in(&t, 22, 32, |_| false, &same, &cwd, &|_| false).is_err());
        // A person's session in the tree (a login shell, a tmux server) is never held ground.
        let human = parse_ps(
            "1 0 /sbin/init
             10 1 sshd
             20 10 sshd
             21 20 bash
             22 21 agent-fleet
             50 10 sshd
             51 50 -bash
             52 51 vim
             60 1 tmux
             61 60 zsh",
        );
        let at = |_: u32| Some("/wt/repo/dv-1-check".to_string());
        for pid in [51, 52, 60, 61] {
            assert!(
                judge_in(&human, 22, pid, |_| false, &homes, &at, &|_| false).is_err(),
                "{pid}"
            );
        }
        // A fleet daemon stays refused wherever it runs.
        assert!(
            judge_in(
                &t,
                22,
                10,
                |_| false,
                &nested,
                &|_| Some("/wt/repo/dv-1-check".into()),
                &|_| false
            )
            .is_err()
        );
    }

    #[test]
    fn an_ssh_orphan_in_an_agents_compact_named_tmp_tree_is_its_and_its_leads_only() {
        // On the gate host: dv-1050's check under /tmp outlived the ssh that started it.
        let t = parse_ps(
            "1 0 /sbin/init
             10 1 sshd
             20 10 sshd
             21 20 bash
             22 21 agent-fleet
             33 1 bun
             34 33 node",
        );
        let tree = "/tmp/dv1050-check-1a2b3c4d";
        let cwd = |_: u32| Some(format!("{tree}/app"));
        let trees = vec![tree.to_string(), "/tmp/other-check".to_string()];
        let none = |_: &str| None;
        let mut s = crate::state::State::default();
        for id in [
            "agent:mac/s/dv-1050",
            "agent:b/s/lead",
            "agent:b/s/stranger",
        ] {
            s.spawned.insert(id.into());
        }
        let named = |d: &str| {
            std::path::Path::new(d)
                .file_name()
                .and_then(|n| n.to_str())
                .and_then(|n| crate::cache::tree_owner(&s, n))
        };
        let lead_of =
            |me: &'static str| move |x: &str| me == "agent:b/s/lead" && x == "agent:mac/s/dv-1050";
        for (me, ok) in [
            ("agent:mac/s/dv-1050", true),
            ("agent:b/s/lead", true),
            ("agent:b/s/stranger", false),
        ] {
            let homes = Homes {
                held: named_trees(me, &trees, &none, &named, &lead_of(me)),
                ..Homes::default()
            };
            for pid in [33, 34] {
                assert_eq!(
                    judge_in(&t, 22, pid, |_| false, &homes, &cwd, &|_| false).is_ok(),
                    ok,
                    "{me} {pid}"
                );
            }
        }
        // A tree a record gives to another agent is not taken by name.
        let theirs = |_: &str| Some("agent:b/s/x-1".to_string());
        assert!(named_trees("agent:mac/s/dv-1050", &trees, &theirs, &named, &|_| false).is_empty());
    }

    #[test]
    fn login_shells_are_read_from_argv() {
        assert_eq!(
            parse_logins(" 51 -bash\n 52 bash -c cargo build\n 53 -zsh -l\n 54 /usr/bin/vim -x\n"),
            vec![51, 53]
        );
    }

    #[test]
    fn the_trees_you_hold_come_from_records_markers_or_your_name_alone() {
        let trees: Vec<String> = [
            "/wt/r/dv-1",
            "/wt/r/dv-1-check",
            "/wt/r/dv-1-shots-x",
            "/wt/r/dv-10",
            "/wt/r/handed",
            "/elsewhere/dv-1-x",
        ]
        .map(String::from)
        .into();
        let recorded = |t: &str| match t {
            "/wt/r/dv-1" => Some("agent:h/s/dv-1".to_string()),
            "/wt/r/handed" => Some("agent:h/s/dv-9".to_string()),
            _ => None,
        };
        let live = [
            "agent:mac/s/dv-1",
            "agent:h/s/dv-1-shots",
            "agent:h/s/dv-10",
        ];
        let got = held_trees("agent:mac/s/dv-1", &trees, &recorded, Some("/wt"), &live);
        assert_eq!(
            got,
            vec!["/wt/r/dv-1-check".to_string()],
            "named for dv-1 alone"
        );
        assert_eq!(
            held_trees(
                "agent:h/s/dv-1",
                &trees,
                &recorded,
                Some("/wt"),
                &["agent:h/s/dv-1"]
            ),
            vec![
                "/wt/r/dv-1".to_string(),
                "/wt/r/dv-1-check".to_string(),
                "/wt/r/dv-1-shots-x".to_string()
            ],
            "a record names it; a name alone, when only dv-1 is live"
        );
        assert!(
            held_trees("agent:h/s/dv-9", &trees, &recorded, None, &[])
                .contains(&"/wt/r/handed".to_string())
        );
    }

    #[test]
    fn a_keep_takes_any_known_agent_of_the_instance_wherever_its_pane_is() {
        let known = |id: &str| ["agent:mac/s/dv-1", "agent:mac/s/root"].contains(&id);
        assert_eq!(
            keep_parties("agent:mac/s/dv-1", "agent:mac/s/dv-1", &known),
            Ok(())
        );
        assert_eq!(
            keep_parties("agent:mac/s/root", "agent:mac/s/dv-1", &known),
            Ok(())
        );
        let who = keep_parties("agent:mac/s/ghost", "agent:mac/s/dv-1", &known).unwrap_err();
        assert!(who.contains("agent:mac/s/ghost"), "{who}");
        let whose = keep_parties("agent:mac/s/root", "agent:mac/s/ghost", &known).unwrap_err();
        assert!(whose.contains("owner agent:mac/s/ghost"), "{whose}");
    }

    #[test]
    fn orphans_are_refused_without_a_record_and_in_another_agents_worktree() {
        let mut t = fleet();
        t.insert(
            700,
            Proc {
                ppid: 1,
                name: "bun".into(),
                args: None,
                service: None,
            },
        );
        t.insert(
            701,
            Proc {
                ppid: 1,
                name: "bun".into(),
                args: None,
                service: None,
            },
        );
        t.insert(
            702,
            Proc {
                ppid: 1,
                name: "bun".into(),
                args: None,
                service: None,
            },
        );
        let cwd = |p: u32| match p {
            700 => Some("/w/mine/web".to_string()),
            701 => Some("/w/other/web".to_string()),
            _ => Some("/w/elsewhere".to_string()),
        };
        let go = |pid, h: &Homes| judge_in(&t, ME, pid, |_| false, h, &cwd, &|_| false);
        assert_eq!(go(700, &mine()), Ok(()));
        let none = go(700, &Homes::default()).unwrap_err();
        assert!(
            none.contains("records no worktree for you to attribute"),
            "{none}"
        );
        // The caller may stand in the other agent's directory; its record still says /w/mine.
        let other = go(701, &mine()).unwrap_err();
        assert!(
            other.contains("orphan in /w/other, a worktree recorded for another agent"),
            "{other}"
        );
        let out = go(702, &mine()).unwrap_err();
        assert!(
            out.contains("an orphan outside your worktree /w/mine"),
            "{out}"
        );
    }

    #[test]
    fn a_dev_server_reparented_out_of_the_agents_tree_is_yours_by_its_worktree() {
        let mut t = fleet();
        // `bun serve.ts &` from the agent's Bash shell, whose shell then exited: ppid 1, or the
        // user's systemd on Linux. A stranger's postgres sits in no worktree of yours.
        t.insert(
            600,
            Proc {
                ppid: 1,
                name: "bun".into(),
                args: None,
                service: None,
            },
        );
        t.insert(
            601,
            Proc {
                ppid: 650,
                name: "vite".into(),
                args: None,
                service: None,
            },
        );
        t.insert(
            650,
            Proc {
                ppid: 1,
                name: "systemd".into(),
                args: None,
                service: None,
            },
        );
        t.insert(
            602,
            Proc {
                ppid: 600,
                name: "esbuild".into(),
                args: None,
                service: None,
            },
        );
        t.insert(
            605,
            Proc {
                ppid: 602,
                name: "worker".into(),
                args: None,
                service: None,
            },
        );
        t.insert(
            603,
            Proc {
                ppid: 1,
                name: "bun".into(),
                args: None,
                service: None,
            },
        );
        t.insert(
            606,
            Proc {
                ppid: 603,
                name: "worker".into(),
                args: None,
                service: None,
            },
        );
        let cwd = |p: u32| match p {
            600..=602 => Some("/w/mine/web".to_string()),
            603 => Some("/w/other/web".to_string()),
            606 => Some("/w/mine/web".to_string()),
            _ => None,
        };
        let go = |pid| judge_in(&t, ME, pid, |_| false, &mine(), &cwd, &|_| false);
        assert_eq!(go(600), Ok(()), "orphan, cwd in my worktree");
        assert_eq!(go(601), Ok(()), "parent is a user systemd");
        assert_eq!(
            go(602),
            Ok(()),
            "a child of the reparented root is the same orphan tree"
        );
        assert_eq!(go(605), Ok(()), "and so is its grandchild");
        assert!(
            go(603).unwrap_err().contains("recorded for another agent"),
            "other worktree"
        );
        assert!(
            go(606).unwrap_err().contains("recorded for another agent"),
            "the other tree's child is not yours even when its own cwd is in your worktree"
        );
        assert!(
            judge_in(&t, ME, 600, |_| false, &Homes::default(), &cwd, &|_| false).is_err(),
            "no worktree known"
        );
        // `/w/mine-two` is not inside `/w/mine`.
        t.insert(
            604,
            Proc {
                ppid: 1,
                name: "bun".into(),
                args: None,
                service: None,
            },
        );
        let cwd2 = |_| Some("/w/mine-two".to_string());
        assert!(judge_in(&t, ME, 604, |_| false, &mine(), &cwd2, &|_| false).is_err());
    }

    #[test]
    fn outside_any_agent_what_your_shell_started_is_yours() {
        let t = parse_ps(
            "1 0 launchd
             10 1 sshd
             11 10 sh
             12 11 agent-fleet
             13 11 sleep
             20 1 sleep",
        );
        assert_eq!(judge(&t, 12, 13, |_| false), Ok(()));
        assert!(
            judge(&t, 12, 20, |_| false)
                .unwrap_err()
                .contains("not yours")
        );
        assert!(
            judge(&t, 12, 11, |_| false)
                .unwrap_err()
                .contains("your own ancestor")
        );
    }

    /// `/proc/<pid>/cmdline` of a signed-out `cursor-agent` 2026.10.01 on Linux, whose `comm`
    /// was `MainThread`; the home is made up.
    #[test]
    fn cursors_node_is_named_cursor_agent_by_the_script_it_runs() {
        let bin = "/h/.local/bin/cursor-agent";
        let dir = "/h/.local/share/cursor-agent/versions/2026.10.01-e373342";
        let js = format!("{dir}/index.js");
        let node = format!("{dir}/node");
        let named = |comm: &str, argv: &[&str]| {
            let mut name = comm.to_string();
            name_program(u32::MAX, &mut name, || argv.to_vec());
            name
        };
        for (comm, argv) in [
            ("MainThread", vec![bin, &js]),
            ("MainThread", vec![bin, "--use-system-ca", &js, "--resume"]),
            ("node", vec![bin, &js]),
            // Its other name, `agent`, and an install whose folders are named otherwise.
            ("MainThread", vec!["/h/.local/bin/agent", &js]),
            ("agent", vec!["agent", &js]),
            ("MainThread", vec![bin, "/opt/x/dist-package/index.js"]),
        ] {
            assert_eq!(named(comm, &argv), CURSOR, "{comm} {argv:?}");
        }
        for (comm, argv) in [
            ("MainThread", vec!["node", "server.js"]),
            ("MainThread", vec!["/usr/bin/node", "/h/app/dist/index.js"]),
            ("MainThread", vec!["node", "x.js", &js]),
            ("node", vec![&node, &js, "worker-server"]),
            ("cursor", vec!["/usr/share/cursor/cursor", &js]),
            ("vim", vec!["vim", &js]),
            ("MainThread", vec![]),
        ] {
            assert_eq!(named(comm, &argv), comm, "{argv:?}");
        }
    }

    /// Grok Build 2.0.25's `comm` is the link it was started by; its `agent` link and its file
    /// started by path are renamed here.
    #[test]
    fn groks_processes_are_named_grok_whatever_link_started_them() {
        let t = tempfile::tempdir().unwrap();
        let file = t.path().join("agent-host-2.0.25-linux-x86_64");
        std::fs::write(&file, "").unwrap();
        let link = t.path().join("agent");
        std::os::unix::fs::symlink(&file, &link).unwrap();
        // No such process, so only the argv can tell.
        let pid = u32::MAX;
        let named = |comm: &str, argv0: &str| {
            let mut name = comm.to_string();
            name_program(pid, &mut name, || vec![argv0]);
            name
        };
        assert_eq!(named("agent", link.to_str().unwrap()), GROK);
        assert_eq!(named("agent-host", "agent-host"), GROK);
        assert_eq!(named("agent-host-2.0.", file.to_str().unwrap()), GROK);
        assert_eq!(named("agent", "agent"), "agent");
        assert_eq!(named("agent", "/usr/bin/ssh-agent"), "agent");
        assert!(agents().contains(&GROK));
        assert!(agent_start("grok 'fix it'", true).is_some());
        for admin in [
            "grok --version",
            "grok whoami",
            "grok usage --json",
            "grok inspect",
        ] {
            assert_eq!(agent_start(admin, false), None, "{admin}");
        }
        assert_eq!(agent_start("grok -p audit", true), None);
        assert!(agent_start("grok --single audit", false).is_some());
    }

    #[test]
    fn a_cursor_agent_is_never_killable_and_the_hook_knows_it() {
        let mut t = fleet();
        t.insert(
            600,
            Proc {
                ppid: 1,
                name: CURSOR.into(),
                args: None,
                service: None,
            },
        );
        assert!(never_killable(&t, 600).is_some());
        assert!(agent_start("cursor-agent", true).is_some());
        assert!(agent_start("cursor-agent 'fix it'", false).is_some());
        for admin in [
            "cursor-agent --version",
            "cursor-agent status",
            "cursor-agent whoami",
            "cursor-agent about",
            "cursor-agent --list-models",
        ] {
            assert_eq!(agent_start(admin, false), None, "{admin}");
        }
        assert_eq!(agent_start("cursor-agent -p audit", true), None);
        assert!(agent_start("cursor-agent -p audit", false).is_some());
        // Those words start a session of another program.
        assert!(agent_start("claude status", false).is_some());
    }

    #[test]
    fn the_hook_and_the_kill_guard_know_omp() {
        // A bare omp run is an unmanaged agent outside herdr, like every AGENTS program.
        let call = |cmd: &str| {
            hook(
                &serde_json::json!({ "tool_name": "Bash", "tool_input": { "command": cmd } })
                    .to_string(),
            )
        };
        assert!(call("omp").unwrap().contains("every agent runs in herdr"));
        assert!(
            call("omp --mode x")
                .unwrap()
                .contains("Blocked: omp --mode x")
        );
        assert!(agent_start("omp", true).is_some());
        // An omp process is an agent wherever it runs: refused, never a killable leftover.
        let mut t = fleet();
        t.insert(
            600,
            Proc {
                ppid: 1,
                name: "omp".into(),
                args: None,
                service: None,
            },
        );
        assert!(is_agent(&t, 600));
        assert!(never_killable(&t, 600).is_some());
    }

    #[test]
    fn a_keep_of_an_owned_pid_names_its_worktree_owner() {
        use crate::event::Level;
        let no_lead = |_: &str| false;
        let impl_ = Some(Level::Implementer);
        let a = "agent:h/s/a".to_string();
        // the owner keeps its own pid, its lead may too
        assert_eq!(
            keep_owner(7, Some(a.clone()), None, "agent:h/s/a", impl_, no_lead),
            Ok(a.clone())
        );
        assert_eq!(
            keep_owner(
                7,
                Some(a.clone()),
                None,
                "agent:h/s/dl",
                impl_,
                |o: &str| { o == "agent:h/s/a" }
            ),
            Ok(a.clone())
        );
        // another agent may not
        assert!(keep_owner(7, Some(a.clone()), None, "agent:h/s/b", impl_, no_lead).is_err());
        // --for has no meaning once a worktree owns the pid
        assert!(
            keep_owner(
                7,
                Some(a),
                Some("agent:h/s/b"),
                "agent:h/s/dl",
                Some(Level::DomainLead),
                no_lead
            )
            .unwrap_err()
            .contains("--for")
        );
    }

    #[test]
    fn a_keep_of_an_unowned_pid_names_the_caller_or_the_for_agent() {
        use crate::event::Level;
        let no_lead = |_: &str| false;
        let impl_ = Some(Level::Implementer);
        let lead = Some(Level::DomainLead);
        let root = Some(Level::RootCoordinator);
        // the caller keeps it for itself by default, whatever its level
        for level in [impl_, lead, root, None] {
            assert_eq!(
                keep_owner(7, None, None, "agent:h/s/impl", level, no_lead),
                Ok("agent:h/s/impl".into()),
                "{level:?}"
            );
        }
        // the agent named in --for itself keeps it too
        assert_eq!(
            keep_owner(
                7,
                None,
                Some("agent:h/s/impl"),
                "agent:h/s/impl",
                impl_,
                no_lead
            ),
            Ok("agent:h/s/impl".into())
        );
        // a domain-lead or the root-coordinator may name another agent
        for level in [lead, root] {
            assert_eq!(
                keep_owner(
                    7,
                    None,
                    Some("agent:h/s/review"),
                    "agent:h/s/dl",
                    level,
                    no_lead
                ),
                Ok("agent:h/s/review".into()),
                "{level:?}"
            );
        }
        // an implementer keeping someone else's unowned pid is refused
        let why = keep_owner(
            7,
            None,
            Some("agent:h/s/review"),
            "agent:h/s/impl",
            impl_,
            no_lead,
        )
        .unwrap_err();
        assert!(why.contains("domain-lead"), "{why}");
        // an implementation-lead is no domain-lead
        assert!(
            keep_owner(
                7,
                None,
                Some("agent:h/s/review"),
                "agent:h/s/il",
                Some(Level::ImplementationLead),
                no_lead
            )
            .is_err()
        );
    }
}

#[cfg(test)]
mod person_tests {
    use super::*;

    /// A table of `(pid, parent, program)`.
    fn table(rows: &[(u32, u32, &str)]) -> Table {
        rows.iter()
            .map(|&(pid, ppid, name)| {
                let p = Proc {
                    ppid,
                    name: name.into(),
                    args: None,
                    service: None,
                };
                (pid, p)
            })
            .collect()
    }

    #[test]
    fn a_person_is_at_a_terminal_with_no_agent_program_above() {
        let own = [
            (1, 0, "init"),
            (2, 1, "tmux: server"),
            (3, 2, "zsh"),
            (4, 3, "agent-fleet"),
        ];
        assert_eq!(person(&table(&own), 4, true), Ok(()));
        // A shell `docker exec` started has no parent in its container.
        let exec = [(7, 0, "bash"), (4, 7, "agent-fleet")];
        assert_eq!(person(&table(&exec), 4, true), Ok(()));
        let why =
            |rows: &[(u32, u32, &str)], terminal| person(&table(rows), 4, terminal).unwrap_err();
        assert!(why(&own, false).contains("terminal"));
        // A `!` line of an agent program, and a pane of a server an agent started.
        let bang = [
            (1, 0, "init"),
            (2, 1, "claude"),
            (3, 2, "bash"),
            (4, 3, "agent-fleet"),
        ];
        assert!(why(&bang, true).contains("agent program"));
        let server = [
            (1, 0, "init"),
            (2, 1, "codex"),
            (3, 2, "herdr"),
            (4, 3, "agent-fleet"),
        ];
        assert!(why(&server, true).contains("agent program"));
        // A parent that cannot be read.
        assert!(why(&own[1..], true).contains("cannot be read"));
        assert!(why(&[(1, 0, "init"), (4, 3, "agent-fleet")], true).contains("cannot be read"));
    }
}
