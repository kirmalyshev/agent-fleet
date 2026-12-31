//! What the host agent samples on its machine: the cost of each agent's process tree, and the
//! git worktrees its agents work in.
//!
//! The worktrees themselves are read in `scan/worktrees.rs`, lock directories in `scan/locks.rs`,
//! what a process has open in `scan/open_files.rs`, stopping one in `scan/stop.rs`, and whose it
//! is (its marks and attribution) in `scan/attribution.rs`.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::Path;

use chrono::{DateTime, Utc};

mod attribution;
mod leftbehind;
mod locks;
mod open_files;
mod stop;
mod worktrees;

pub use crate::platform::Proc;
pub(crate) use crate::platform::{
    argvs as argvs_of, cwd as cwd_of, program_file as exe_of, started as started_of,
};
pub(crate) use attribution::*;
pub(crate) use leftbehind::*;
pub(crate) use locks::*;

/// How often a host scans.
pub(crate) const EVERY: std::time::Duration = std::time::Duration::from_secs(300);

pub(crate) use open_files::*;
pub(crate) use stop::*;
pub(crate) use worktrees::*;

/// ponytail: "mcp" in a non-flag argv word marks an MCP server started through a shell
/// (`npx -y some-mcp`, `docker run … github-mcp-server`); a task naming mcp counts too.
pub(crate) fn is_mcp(p: &Proc) -> bool {
    p.args.as_deref().is_some_and(|a| {
        a.split_whitespace()
            .any(|w| !w.starts_with('-') && w.to_lowercase().contains("mcp"))
    })
}

/// Every process on this machine at one moment. Empty outside Linux and macOS.
#[derive(Debug, Default)]
pub struct Procs(pub HashMap<u32, Proc>);

/// `all`, each process that runs an agent program under another name named by it.
fn named(mut all: HashMap<u32, Proc>) -> HashMap<u32, Proc> {
    for (&pid, p) in &mut all {
        let args = p.args.as_deref().unwrap_or("");
        crate::kill::name_program(pid, &mut p.name, || args.split(' ').collect());
    }
    all
}

impl Procs {
    pub fn read() -> Self {
        Self(named(crate::platform::processes()))
    }

    /// `root` and everything under it; empty if `root` is gone.
    pub fn tree(&self, root: u32) -> Vec<u32> {
        if !self.0.contains_key(&root) {
            return Vec::new();
        }
        let mut children: HashMap<u32, Vec<u32>> = HashMap::new();
        for (&pid, p) in &self.0 {
            children.entry(p.ppid).or_default().push(pid);
        }
        // A racy table or pid reuse can make the parent graph cyclic: visit each pid once.
        let (mut out, mut todo, mut seen) = (Vec::new(), vec![root], HashSet::from([root]));
        while let Some(pid) = todo.pop() {
            out.push(pid);
            todo.extend(
                children
                    .get(&pid)
                    .into_iter()
                    .flatten()
                    .filter(|c| seen.insert(**c)),
            );
        }
        out
    }

    /// `pid` or an ancestor of it is in `pids` — e.g. a program under its own `app-server`.
    pub fn under_any(&self, pid: u32, pids: &HashSet<u32>) -> bool {
        let mut at = Some(pid);
        for _ in 0..64 {
            let Some(cur) = at else { return false };
            if pids.contains(&cur) {
                return true;
            }
            at = self.0.get(&cur).map(|p| p.ppid);
        }
        false
    }

    /// `pid` or an ancestor of it has `name` — e.g. a process inside a herdr pane.
    pub fn under(&self, pid: u32, name: &str) -> bool {
        let mut at = Some(pid);
        for _ in 0..64 {
            let Some(p) = at.and_then(|p| self.0.get(&p)) else {
                return false;
            };
            if p.name == name {
                return true;
            }
            at = Some(p.ppid);
        }
        false
    }

    /// Resident memory (KiB) and CPU so far (ms) of `pids`.
    pub fn sum(&self, pids: &[u32]) -> (u64, u64) {
        pids.iter()
            .filter_map(|p| self.0.get(p))
            .fold((0, 0), |(r, c), p| (r + p.rss_kb, c + p.cpu_ms))
    }

    /// CPU percent of one core that `pids` used between `earlier` and now, `ms` apart. A
    /// process missing from `earlier` started since, so all of its time counts.
    pub fn cpu_pct(&self, earlier: &Procs, pids: &[u32], ms: u64) -> u32 {
        let used: u64 = pids
            .iter()
            .filter_map(|p| {
                Some(
                    self.0
                        .get(p)?
                        .cpu_ms
                        .saturating_sub(earlier.0.get(p).map_or(0, |e| e.cpu_ms)),
                )
            })
            .sum();
        (used * 100 / ms.max(1)) as u32
    }
}

/// Processes running in a worktree, or in a deleted directory beside worktrees (orphans).
#[derive(Debug, Default, PartialEq)]
pub struct Group {
    pub pids: Vec<u32>,
    pub orphaned: bool,
}

/// The terminal multiplexer and the shells of its panes are never a worktree's processes:
/// they are the operator's own, whatever directory they sit in.
pub(crate) fn is_terminal(procs: &Procs, p: &Proc) -> bool {
    p.name == "herdr"
        || procs
            .0
            .get(&p.ppid)
            .is_some_and(|parent| parent.name == "herdr")
}

/// Groups processes not in `exclude` by the worktree their cwd is in (the deepest one).
///
/// An orphan is a process whose cwd was deleted together with its worktree: the cwd is in no
/// worktree that exists, it lies in a directory that holds linked worktrees, and the worktree
/// directory it names is gone from disk (`exists`; an error is unknown, never gone). Orphan
/// groups never mix with a live worktree's processes. A process in a deleted subdirectory
/// of a live worktree belongs to that worktree; it is not an orphan. A process a service manager owns is the manager's, never a
/// worktree's: it joins no group at all.
pub fn by_worktree(
    procs: &Procs,
    exclude: &HashSet<u32>,
    worktrees: &[(String, bool)],
    exists: impl Fn(&str) -> Option<bool>,
) -> BTreeMap<String, Group> {
    let inside = |cwd: &str, dir: &str| cwd == dir || cwd.starts_with(&format!("{dir}/"));
    let homes: BTreeSet<&str> = worktrees
        .iter()
        .filter(|(_, linked)| *linked)
        .filter_map(|(p, _)| Path::new(p).parent()?.to_str())
        .collect();
    let mut out: BTreeMap<String, Group> = BTreeMap::new();
    for (&pid, p) in &procs.0 {
        let Some(cwd) = p.cwd.as_deref() else {
            continue;
        };
        if exclude.contains(&pid) || is_terminal(procs, p) || p.service.is_some() {
            continue;
        }
        let live = worktrees
            .iter()
            .filter(|(w, _)| inside(cwd, w))
            .max_by_key(|(w, _)| w.len());
        if let Some((wt, _)) = live {
            out.entry(wt.clone()).or_default().pids.push(pid);
            continue;
        }
        if !p.deleted {
            continue;
        }
        let Some(home) = homes
            .iter()
            .filter(|h| inside(cwd, h) && cwd != **h)
            .max_by_key(|h| h.len())
        else {
            continue;
        };
        // The worktree's own directory, one level under its home.
        let rest = &cwd[home.len() + 1..];
        let root = format!("{home}/{}", rest.split('/').next().unwrap_or(rest));
        if exists(&root) != Some(false) || worktrees.iter().any(|(w, _)| inside(w, &root)) {
            continue;
        }
        let g = out.entry(root).or_default();
        g.pids.push(pid);
        g.orphaned = true;
    }
    for g in out.values_mut() {
        g.pids.sort_unstable();
    }
    out
}

/// Whether `pid` in `table` is still the process attempt `pinned` names: the exact start,
/// readable, and not a zombie. `kill` checks it before TERM and again before KILL.
pub fn same_attempt(table: &Procs, pid: u32, pinned: Option<DateTime<Utc>>) -> bool {
    pinned.is_some_and(|s| {
        table
            .0
            .get(&pid)
            .is_some_and(|p| !p.zombie && p.started == Some(s))
    })
}

pub fn alive(pid: u32) -> bool {
    // SAFETY: signal 0 only checks that the process exists.
    pid > 0
        && (unsafe { libc::kill(pid as i32, 0) } == 0
            || std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM))
}

/// `pid`'s start as `<boot id> <ticks since boot>`, which a stepped clock leaves alone; `None`
/// off Linux.
pub(crate) fn boot_identity(pid: u32) -> Option<String> {
    let start = crate::platform::boot_start(pid)?;
    Some(format!("{} {}", start.boot_id, start.ticks))
}

/// A pid that is gone, or whose process start moved on (a reused pid), is gone. The boot
/// identity decides where there is one: the start as a time of day moves with the clock.
pub(crate) fn gone(pid: u32, started: Option<i64>, identity: Option<&str>) -> bool {
    if !alive(pid) {
        return true;
    }
    if let (Some(was), Some(now)) = (identity, boot_identity(pid)) {
        return was != now;
    }
    matches!(
        (started, started_of(pid)),
        (Some(was), Some(now)) if was != now.timestamp()
    )
}

/// What Grok Build's sandbox leaves in its own folder for every run: an empty locked file and an
/// empty locked folder, named by the host pid of the `bwrap` around that Grok. Those of ended
/// processes go. Even a run that still had them mounted would keep its denials
/// (`scripts/grok-live-proof.sh`).
/// Only an empty one can: a file with bytes is kept, and a folder is removed with `rmdir`.
pub fn remove_sandbox_leftovers(grok_home: &Path) {
    let Ok(entries) = std::fs::read_dir(grok_home) else {
        return;
    };
    for e in entries.flatten() {
        let name = e.file_name();
        let Some(name) = name.to_str() else { continue };
        let Some((kind, pid)) = name.rsplit_once('.') else {
            continue;
        };
        if pid.parse().map_or(true, alive) {
            continue;
        }
        let path = e.path();
        let gone = match kind {
            "sandbox-blocked-dir" => std::fs::remove_dir(&path),
            "sandbox-blocked"
                if std::fs::symlink_metadata(&path).is_ok_and(|m| m.is_file() && m.len() == 0) =>
            {
                std::fs::remove_file(&path)
            }
            _ => continue,
        };
        if let Err(why) = gone {
            eprintln!("agent-fleet host: {} kept: {why}", path.display());
        }
    }
}

/// `GROK_HOME` as an agent the fleet starts gets it.
pub fn grok_home(home: &Path) -> std::path::PathBuf {
    std::env::var_os("GROK_HOME")
        .filter(|v| !v.is_empty())
        .map_or_else(|| home.join(".grok"), Into::into)
}

fn mtime(p: &Path) -> Option<DateTime<Utc>> {
    Some(std::fs::metadata(p).ok()?.modified().ok()?.into())
}

fn line(p: &Path, n: usize) -> Option<String> {
    let s = std::fs::read_to_string(p).ok()?;
    let l = s.lines().nth(n)?.trim();
    (!l.is_empty()).then(|| l.to_string())
}

/// A reparented device/test tool whose device is gone must outlive its session by this
/// much before that is proof it can never work again.
pub const STRAY_MIN: chrono::Duration = chrono::Duration::hours(2);

/// A reparented device/test tool whose process-group leader is dead needs only a short
/// floor: long enough that a script mid-`exec` — its leader gone for a breath — is not
/// caught in the gap.
pub const STRAY_LEADER_MIN: chrono::Duration = chrono::Duration::minutes(2);

/// The `ios` check preset's device tools (`[checks] ios = true`; callers apply this only with
/// the preset on): `true` when the process is a device or test tool a dead session can leave
/// behind:
/// `xcodebuild`, `maestro`, `simctl`, `idb`, `xctest`, `ios-deploy`, `idevice*`, the WDA runner, `log stream`, or a
/// `java` running maestro — the CLI's real name, since it runs as `java -classpath
/// …/.maestro/lib/… maestro.cli.AppKt`.
pub(crate) fn device_tool(p: &Proc) -> bool {
    matches!(
        p.name.as_str(),
        "xcodebuild" | "maestro" | "simctl" | "idb" | "xctest" | "ios-deploy"
    ) || p.name.starts_with("WebDriverAgentRunner")
        // libimobiledevice: idevicesyslog, idevice_id, ideviceinstaller and the rest.
        || p.name.starts_with("idevice")
        || (p.name == "log" && p.args.as_deref().is_some_and(|a| a.contains("log stream")))
        || (p.name == "java"
            && p.args
                .as_deref()
                .is_some_and(|a| a.contains("maestro.cli.AppKt") || a.contains("/.maestro/lib/")))
}

/// A cheap prefilter: reparented to init and tool-shaped — worth collecting device lists for.
/// The real proof is `stray`.
pub fn may_be_stray(p: &Proc) -> bool {
    p.ppid == 1 && device_tool(p) && !hand_run(p)
}

/// `abcdef01-2345-6789-abcd-ef0123456789` — the shape a UDID argument takes.
pub(crate) fn udid_shaped(w: &str) -> bool {
    w.len() == 36
        && w.chars().filter(|&c| c == '-').count() == 4
        && w.chars().all(|c| c.is_ascii_hexdigit() || c == '-')
}

/// Every UDID-shaped word in `devicectl`/`simctl` output.
pub fn udids(s: &str) -> HashSet<String> {
    s.split_whitespace()
        .filter(|w| udid_shaped(w))
        .map(str::to_string)
        .collect()
}

/// Every UDID-shaped run in `s`, including one inside a path or a `key=value` argument.
pub fn embedded_udids(s: &str) -> HashSet<String> {
    s.split(|c: char| !(c.is_ascii_hexdigit() || c == '-'))
        .filter(|w| udid_shaped(w))
        .map(|w| w.to_ascii_lowercase())
        .collect()
}

/// The UDID the tool's argv targets: `id=` inside `-destination`, `--udid`/`-d`'s word, then
/// the first UDID-shaped bare argument (a `simctl` verb takes its device positionally).
fn device_of(args: &str) -> Option<String> {
    let w: Vec<&str> = args.split_whitespace().collect();
    for (i, t) in w.iter().enumerate() {
        if t.starts_with("-destination")
            && let Some(id) = [*t, w.get(i + 1).copied().unwrap_or("")]
                .iter()
                .flat_map(|s| s.split(','))
                .find_map(|p| p.strip_prefix("id="))
        {
            return Some(id.to_string());
        }
        if (*t == "--udid" || *t == "-d")
            && let Some(u) = w.get(i + 1)
        {
            return Some(u.to_string());
        }
        if let Some(u) = t.strip_prefix("--udid=") {
            return Some(u.to_string());
        }
    }
    w.iter().find(|t| udid_shaped(t)).map(|s| s.to_string())
}

/// A process reparented to init that can do no more work, proved two ways. Its
/// process-group leader's pid is the group id itself: a group id no live process owns is
/// a dead session, so a device/test tool in it past `STRAY_LEADER_MIN` is an orphan
/// whatever its device — the floor only spares a script mid-`exec`. A tool whose leader
/// is alive needs the older proof: `STRAY_MIN` old and aiming at a UDID in `live` — the
/// devices still connected or booted — nowhere. A tool that names no device, one we
/// cannot date, and (for the second proof) a `live` the toolchain could not produce are
/// never proved.
pub fn stray(
    procs: &Procs,
    pid: u32,
    live: Option<&HashSet<String>>,
    now: DateTime<Utc>,
) -> Option<&'static str> {
    let p = procs.0.get(&pid)?;
    // A person runs these as much as an agent does, so the name alone proves nothing and
    // reports nothing: only a fleet origin does (`judge`).
    if p.ppid != 1 || !device_tool(p) || hand_run(p) {
        return None;
    }
    let age = now - p.started?;
    if age >= STRAY_LEADER_MIN
        && p.pgid
            .is_some_and(|g| g != pid && !procs.0.contains_key(&g) && !group_has_live_job(procs, g))
    {
        return Some("group leader dead");
    }
    let dev = p.args.as_deref().and_then(device_of)?;
    (age >= STRAY_MIN && live.is_some_and(|l| !l.contains(&dev))).then_some("device gone")
}

/// The device tools a person runs by hand: libimobiledevice's and `ios-deploy`.
fn hand_run(p: &Proc) -> bool {
    p.name.starts_with("idevice") || p.name == "ios-deploy"
}

/// A live non-tool member of group `g` (a `make`, a script): the group's job still runs, its
/// leader was only a `nohup` shell that exited (#157). A hand-run tool is such a job too.
fn group_has_live_job(procs: &Procs, g: u32) -> bool {
    procs
        .0
        .values()
        .any(|m| m.pgid == Some(g) && !m.zombie && (!device_tool(m) || hand_run(m)))
}

/// An ssh ControlMaster: one ControlPersist backgrounded (ssh retitles it `ssh: <ControlPath>
/// [mux]`, init is its parent), or one started by hand (`-M`, alone or in a flag cluster, or a
/// ControlMaster option other than `no`). Every later ssh/git call rides its socket.
pub fn ssh_master(args: Option<&str>) -> bool {
    let Some(a) = args else { return false };
    if a.starts_with("ssh: ") && a.trim_end().ends_with("[mux]") {
        return true;
    }
    let mut w = a.split_whitespace();
    if w.next()
        .is_none_or(|argv0| argv0.rsplit('/').next() != Some("ssh"))
    {
        return false;
    }
    let w: Vec<&str> = w.collect();
    let master_opt = |o: &str| {
        o.strip_prefix("ControlMaster=")
            .is_some_and(|v| !v.eq_ignore_ascii_case("no"))
    };
    w.iter()
        .enumerate()
        .any(|(i, f)| match f.strip_prefix('-') {
            Some("o") => w.get(i + 1).is_some_and(|o| master_opt(o)),
            Some(o) if o.starts_with('o') => master_opt(&o[1..]),
            Some(c) => {
                !c.is_empty() && c.chars().all(|x| x.is_ascii_alphabetic()) && c.contains('M')
            }
            None => false,
        })
}

/// Processes that detach to init by design, each owned through something still live: an ssh
/// ControlMaster (`ssh_master`: every session on its socket rides it, #300) and a crashpad
/// handler while the browser it was started for lives (`crashpad_held`, #324). Neither is ever
/// an orphan while that holds; a crashpad whose browser is gone is one again.
pub fn detached_by_design(procs: &Procs) -> HashSet<u32> {
    procs
        .0
        .iter()
        .filter(|(_, p)| ssh_master(p.args.as_deref()) || crashpad_held(p, procs))
        .map(|(&pid, _)| pid)
        .collect()
}

/// argv[0] of a one-line argv: up to the first ` --` (a path may hold spaces).
fn argv0(args: &str) -> &str {
    args.split(" --").next().unwrap_or(args).trim_end()
}

/// The install a crashpad handler belongs to: its `.app` bundle on macOS
/// (`/Applications/Google Chrome.app/`), else its binary's directory (`/opt/google/chrome/`).
fn crashpad_install(args: &str) -> Option<&str> {
    let a = argv0(args);
    if !a.rsplit('/').next()?.contains("crashpad_handler") {
        return None;
    }
    Some(match a.find(".app/") {
        Some(i) => &a[..i + 5],
        None => &a[..a.rfind('/')? + 1],
    })
}

/// How long after its browser starts Chrome (or an Electron app) starts its crashpad handler.
const CRASHPAD_START: i64 = 30;

/// Whether `p` is a crashpad handler whose browser lives: a main process (no `--type=`) of the
/// same install that started at most `CRASHPAD_START` s before it. The crashpad database is no
/// tie (Chrome keeps the default one whatever `--user-data-dir` says), and another Chrome of
/// the same install, started later, does not hold a dead one's handler.
fn crashpad_held(p: &Proc, procs: &Procs) -> bool {
    let (Some(args), Some(at)) = (p.args.as_deref(), p.started) else {
        return false;
    };
    let Some(install) = crashpad_install(args) else {
        return false;
    };
    procs.0.values().any(|b| {
        b.args.as_deref().is_some_and(|ba| {
            argv0(ba).starts_with(install)
                && crashpad_install(ba).is_none()
                && !ba.contains(" --type=")
        }) && b.started.is_some_and(|bs| {
            let d = (at - bs).num_seconds();
            (0..=CRASHPAD_START).contains(&d)
        })
    })
}

/// Drop every process detached by design (`detached_by_design`), and what runs under one (an
/// ssh master's ProxyCommand), from `proved`: killing one cuts what it serves. Proofs that skip
/// `fleet_pids` already skip them; this covers the ones that do not (device and lock proofs).
pub fn spare_detached(procs: &Procs, proved: &mut HashMap<u32, String>) {
    let held = detached_by_design(procs);
    proved.retain(|&p, _| !held.contains(&p) && !procs.under_any(p, &held));
}

/// Drop every process with a live `agent-fleet` process at or under it from `proved`, and
/// everything under one (a pipeline's `tail` beside the merge): a shell backgrounded around
/// `agent-fleet merge` waits on it, it is no orphan (#377). Once that child exits, the other
/// proofs apply again.
pub fn spare_fleet_waits(procs: &Procs, proved: &mut HashMap<u32, String>) {
    let waiting: HashSet<u32> = proved
        .keys()
        .copied()
        .filter(|&p| {
            procs
                .tree(p)
                .iter()
                .any(|c| procs.0[c].name == "agent-fleet" && !procs.0[c].zombie)
        })
        .collect();
    proved.retain(|&p, _| !procs.under_any(p, &waiting));
}

/// Of the pids `proved`, drop every one a service manager owns: service-managed is
/// intentional, never an orphan. Returns pid → unit for exactly the spared pids — the
/// set `proc.service` reports.
pub fn spare_services(procs: &Procs, proved: &mut HashMap<u32, String>) -> HashMap<u32, String> {
    let mut serviced = HashMap::new();
    proved.retain(
        |&pid, _| match procs.0.get(&pid).and_then(|p| p.service.as_deref()) {
            Some(u) => {
                serviced.insert(pid, u.to_string());
                false
            }
            None => true,
        },
    );
    serviced
}

/// `pid`'s full argv as `ps` shows it (a retitled process shows its title): `Ok(None)` when the
/// process is gone, `Err` when it is alive and `ps` could not say.
pub fn args_of(pid: u32) -> Result<Option<String>, String> {
    let out = std::process::Command::new("ps")
        .args(["-ww", "-o", "args=", "-p", &pid.to_string()])
        .output()
        .map_err(|e| format!("ps: {e}"))?;
    let s = String::from_utf8_lossy(&out.stdout).trim().to_string();
    match (out.status.success() && !s.is_empty(), alive(pid)) {
        (true, _) => Ok(Some(s)),
        (false, false) => Ok(None),
        (false, true) => Err(format!("ps exited {} with no argv", out.status)),
    }
}

/// Every process still parented into a proved orphan joins the proof, inheriting its
/// ancestor's `why` — except the fleet's own pids and everything under one.
pub fn descendants(procs: &Procs, proved: &mut HashMap<u32, String>) {
    let guarded = fleet_pids(procs);
    loop {
        let new: Vec<(u32, String)> = procs
            .0
            .iter()
            .filter(|(k, p)| {
                !proved.contains_key(*k)
                    && proved.contains_key(&p.ppid)
                    && !guarded.contains(*k)
                    && !procs.under_any(**k, &guarded)
            })
            .map(|(&k, p)| (k, proved[&p.ppid].clone()))
            .collect();
        if new.is_empty() {
            break;
        }
        proved.extend(new);
    }
}

/// `codex app-server daemon`, `claude daemon` and friends: an agent program's own
/// infrastructure, not an agent session — `true` when `pid`'s argv carries an
/// `app-server` or `daemon` in the subcommand slot. Only the first argument counts: a
/// `daemon` inside a `-p` prompt (which `ps -o args=` shows unquoted) is no daemon.
pub fn daemonish(pid: u32) -> bool {
    is_infra(&crate::platform::argv(pid))
}

fn is_infra(argv: &[String]) -> bool {
    argv.get(1)
        .is_some_and(|t| t == "app-server" || t == "daemon")
}

/// `cwd` inside `dir` (`dir` itself or under it).
pub fn inside(cwd: &str, dir: &str) -> bool {
    cwd == dir || cwd.starts_with(&format!("{dir}/"))
}

/// Whether a live keep covers `pid` in this process table: the pid itself, or a descendant
/// of the still-running process the keep named, whatever its cwd, started at or after it.
/// Callers about to signal use the live table so a keep written after the last scan still
/// vetoes the signal.
pub fn keep_covers(
    state: &crate::state::State,
    procs: &Procs,
    host: &str,
    pid: u32,
    now: DateTime<Utc>,
) -> bool {
    covering_keep(state, procs, host, pid, now).is_some()
}

/// The live keep `keep_covers` finds, for a refusal that names it.
pub fn covering_keep<'a>(
    state: &'a crate::state::State,
    procs: &Procs,
    host: &str,
    pid: u32,
    now: DateTime<Utc>,
) -> Option<&'a crate::state::Kept> {
    let p = procs.0.get(&pid)?;
    state.covering_keep(
        host,
        pid,
        p.started,
        p.start.as_ref(),
        |k| {
            procs
                .0
                .get(&k.pid)
                .is_some_and(|x| k.names(x.started, x.start.as_ref()))
                && procs.under_any(pid, &HashSet::from([k.pid]))
        },
        now,
    )
}

/// The keep covering `pid` under the automation rule: an `until`-less keep lapsed only
/// because its owner is down still blocks automatic proof or stop.
fn covering_keeps_for_automation<'a>(
    state: &'a crate::state::State,
    procs: &Procs,
    host: &str,
    pid: u32,
    now: DateTime<Utc>,
) -> Vec<&'a crate::state::Kept> {
    let Some(p) = procs.0.get(&pid) else {
        return Vec::new();
    };
    state.covering_keeps_for_automation(
        host,
        pid,
        p.started,
        p.start.as_ref(),
        |k| {
            procs
                .0
                .get(&k.pid)
                .is_some_and(|x| k.names(x.started, x.start.as_ref()))
                && procs.under_any(pid, &HashSet::from([k.pid]))
        },
        now,
    )
}

/// Whether `pid` ran before the fleet or before its project was connected, or may have: nothing
/// the fleet does by itself signals it (#2968). One no longer in the table has nothing to spare.
pub(crate) fn before_fleet(procs: &Procs, pid: u32) -> bool {
    procs.0.get(&pid).is_some_and(|p| {
        crate::since::here().older_program(p.started)
            || before_its_project(p, &crate::connected_since::here())
    })
}

/// Whether `p` started before the project in whose folder it runs, main checkout or worktree, was
/// connected: the rule for trees (`List::age`). In a tree the fleet or its agent made the
/// computer's time alone holds, as for the tree itself. No git runs here.
fn before_its_project(p: &Proc, list: &crate::connected_since::List) -> bool {
    use crate::connected_since::{List, folder};
    if matches!(list, List::NoFile | List::Unknown(_)) {
        return *list != List::NoFile;
    }
    let older = |at: Option<&Path>| list.age(at).older_program(p.started);
    let Some(cwd) = p.cwd.as_deref() else {
        return older(None);
    };
    let gone = p.deleted || !Path::new(cwd).exists();
    if gone {
        // git keeps its folder for a worktree that was only deleted, and in it the birth record.
        // One made after `p` started is of another tree at that path.
        for (at, _) in list.all() {
            let trees = std::fs::read_dir(Path::new(at).join("worktrees"));
            for admin in trees.into_iter().flatten().flatten().map(|e| e.path()) {
                let dot = std::fs::read_to_string(admin.join("gitdir")).unwrap_or_default();
                let Some(tree) = dot.trim().strip_suffix("/.git") else {
                    continue;
                };
                if inside(cwd, tree) {
                    let ours = birth(&admin).is_some_and(|b| p.started >= Some(b.at));
                    return !ours && older(Some(Path::new(at)));
                }
            }
        }
    }
    // Each repository around it: a submodule is in the project that has it.
    for top in (Path::new(cwd).ancestors()).filter(|d| d.join(".git").exists()) {
        if worktree_gitdir(&top.to_string_lossy()).is_some_and(|gd| birth(&gd).is_some()) {
            return false;
        }
        let at = folder(top);
        if older(at.as_deref()) {
            return true;
        }
        if at.is_some_and(|at| list.of(&at).is_some()) {
            return false;
        }
    }
    gone && older(None)
}

/// `keep_covers` with the automation rule: an `until`-less keep lapsed only because its
/// owner is down still blocks automatic proof or stop.
pub fn keep_covers_for_automation(
    state: &crate::state::State,
    procs: &Procs,
    host: &str,
    pid: u32,
    now: DateTime<Utc>,
) -> bool {
    before_fleet(procs, pid)
        || !covering_keeps_for_automation(state, procs, host, pid, now).is_empty()
}

/// Drop every scan proof a standing keep record or live cover spares after the proof has
/// descended through the process tree: the kept pid itself and its whole subtree, whatever
/// each descendant's cwd.
pub fn spare_kept(
    state: &crate::state::State,
    procs: &Procs,
    host: &str,
    proved: &mut HashMap<u32, String>,
    now: DateTime<Utc>,
) {
    proved.retain(|pid, _| {
        state.keep_unexpired(host, *pid, now).is_none()
            && !keep_covers_for_automation(state, procs, host, *pid, now)
    });
}

/// Finish one scan's orphan proofs in the host's order. Proof first descends through the
/// live parentage, then the independent spare rules and finally the keep cover drop what is
/// intentional. The order is load-bearing: a kept process can carry proof down to a descendant
/// its own cover does not prove, such as an older process attempt.
pub fn finalize_orphan_proofs(
    state: &crate::state::State,
    procs: &Procs,
    host: &str,
    proved: &mut HashMap<u32, String>,
    now: DateTime<Utc>,
) -> HashMap<u32, String> {
    descendants(procs, proved);
    spare_detached(procs, proved);
    spare_fleet_waits(procs, proved);
    // A service manager's own process is intentional however it reparents: it
    // carries no orphan proof, and `proc.service` names its unit for the views.
    let serviced = spare_services(procs, proved);
    // A zombie has exited: nothing to prove orphaned or to kill. No live start, no
    // proof: the scan cannot name the process attempt a later kill would have to match.
    proved.retain(|p, _| {
        procs
            .0
            .get(p)
            .is_some_and(|x| !x.zombie && x.started.is_some())
    });
    // What a live keep covers is no orphan: the kept pid, or a descendant of it
    // started at or after it, whatever its cwd. It carries no proof, so the reports
    // skip it, no hot-group stop can prove it killable, and a stale record clears below.
    spare_kept(state, procs, host, proved, now);
    // Nor is what ran before the fleet, which is the person's (#2968).
    proved.retain(|p, _| !before_fleet(procs, *p));
    serviced
}

/// Whether a stop that ends `retiring`'s own keeps must still spare `pid` for another
/// agent's cover.
pub fn keep_protected_except(
    state: &crate::state::State,
    procs: &Procs,
    host: &str,
    pid: u32,
    now: DateTime<Utc>,
    retiring: &str,
) -> bool {
    before_fleet(procs, pid)
        || covering_keeps_for_automation(state, procs, host, pid, now)
            .iter()
            .any(|k| k.agent != retiring)
}

/// `dir` with its symlinks resolved, as a process's cwd is reported (macOS's `/var` is
/// `/private/var`); as given when it cannot be resolved.
///
/// Each component also takes the casing the directory entry has, so a miscased spelling
/// and the true one give the same string on a case-insensitive filesystem (#621).
pub fn real(dir: &str) -> String {
    let Ok(p) = std::fs::canonicalize(dir) else {
        return dir.to_string();
    };
    let mut out = std::path::PathBuf::new();
    for c in p.components() {
        match c {
            std::path::Component::Normal(n) => {
                let n = n.to_string_lossy();
                let swapped: String = n
                    .chars()
                    .map(|ch| {
                        if ch.is_lowercase() {
                            ch.to_uppercase().next().unwrap_or(ch)
                        } else {
                            ch.to_lowercase().next().unwrap_or(ch)
                        }
                    })
                    .collect();
                // Only a filesystem that answers to the swapped casing can misspell it;
                // elsewhere (case-sensitive) the entry is read as is, with no directory read.
                let name = if swapped != *n && out.join(&*swapped).exists() {
                    entry_cased(&out, &n)
                } else {
                    n.to_string()
                };
                out.push(name);
            }
            c => out.push(c),
        }
    }
    out.to_string_lossy().into()
}

/// The name of the entry in `parent` that is `name` or, failing an exact one, equals it
/// ignoring case; `name` when neither exists.
fn entry_cased(parent: &Path, name: &str) -> String {
    let names: Vec<String> = std::fs::read_dir(parent)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    names
        .iter()
        .find(|n| *n == name)
        .or_else(|| {
            names
                .iter()
                .find(|n| n.to_lowercase() == name.to_lowercase())
        })
        .cloned()
        .unwrap_or_else(|| name.to_string())
}

/// `pid` and its ancestors in `procs`.
pub fn lineage(procs: &Procs, pid: u32) -> HashSet<u32> {
    let mut out = HashSet::from([pid]);
    let mut at = pid;
    while let Some(p) = procs.0.get(&at).map(|p| p.ppid) {
        if p == 0 || !out.insert(p) {
            break;
        }
        at = p;
    }
    out
}

/// Every process on this machine with its cwd, or `None` when cwds cannot be read.
pub fn table() -> Option<Procs> {
    with_cwds(Procs::read(), || {
        let out = std::process::Command::new(lsof_path())
            .args(["-w", "-a", "-d", "cwd", "-Fpn"])
            .output()
            .ok()?;
        Some(String::from_utf8_lossy(&out.stdout).into_owned())
    })
}

/// `table` off the async runtime, with a bound: a `lsof` walk or a /proc scan blocks a thread
/// of the blocking pool for up to `BLOCK_MAX`, never the runtime itself. `None` when it cannot
/// answer or ran out of time.
pub async fn table_wait() -> Option<Procs> {
    tokio::time::timeout(BLOCK_MAX, tokio::task::spawn_blocking(table))
        .await
        .ok()?
        .ok()?
}

/// Whether a process table is evidence enough for absence-based clears. An empty table is
/// broken, not proof every process died; one with no working directories at all cannot
/// re-prove cwd-backed scan state, so clearing from it would turn a failed `lsof` read into
/// mass loss of proof.
pub fn clear_safe(procs: &Procs) -> bool {
    !procs.0.is_empty() && procs.0.values().any(|p| p.cwd.is_some())
}

/// Longest a blocking machine read (`lsof`, `du`) may take before the caller moves on without it.
const BLOCK_MAX: std::time::Duration = std::time::Duration::from_secs(30);

/// Session multiplexers a user owns wherever they run. One launched inside the tree
/// daemonizes — reparented, its own session — and keeps the tree as its cwd, which reads
/// exactly like a leftover root; what `stop` would then signal is every pane the server
/// holds, wherever those panes run. A mux is never a leftover and nothing under it is ours.
const MUXES: &[&str] = &["tmux", "screen", "zellij", "abduco", "dtach"];

/// A multiplexer by any of the names it takes: `comm` can carry a suffix (`tmux: server`)
/// or a case (a daemonized `SCREEN`), and argv0's basename is a fallback for both.
fn mux_named(p: &Proc) -> bool {
    fn base(s: &str) -> &str {
        let s = s.rsplit('/').next().unwrap_or(s).trim_start_matches('-');
        s.split(':').next().unwrap_or(s)
    }
    let argv0 = p.args.as_deref().and_then(|a| a.split_whitespace().next());
    std::iter::once(p.name.as_str())
        .chain(argv0)
        .any(|n| MUXES.iter().any(|m| base(n).eq_ignore_ascii_case(m)))
}

/// A login shell: argv0 carries the `-` mark (`-zsh`) sshd and terminals start a person's
/// session with — `comm` drops the dash, so argv is what `kill`'s `login_shells` reads too.
/// What one holds is a person's session: never signalled, and nothing under it is the
/// fleet's.
fn login_shell(p: &Proc) -> bool {
    p.args
        .as_deref()
        .and_then(|a| a.split_whitespace().next())
        .is_some_and(|argv0| argv0.starts_with('-'))
}

/// Pids that must never be a retiring agent's leftovers: the multiplexer, an `agent-fleet`
/// process (the host, a running retire or kill — another agent's CLI included), every agent
/// program (`kill::agents`), a session multiplexer's server (`MUXES`), and what detaches to
/// init by design (`detached_by_design`: an ssh ControlMaster, a live Chrome's crashpad
/// handler). Anything under one of them is somebody else's too.
pub(crate) fn fleet_pids(procs: &Procs) -> HashSet<u32> {
    let mut out: HashSet<u32> = procs
        .0
        .iter()
        .filter(|(_, p)| {
            p.name == "herdr"
                || p.name == "agent-fleet"
                || crate::kill::agents().contains(&p.name.as_str())
                || mux_named(p)
        })
        .map(|(&pid, _)| pid)
        .collect();
    out.extend(detached_by_design(procs));
    out
}

/// What attribution never signals (#449): `fleet_pids`, plus a person's login shell —
/// a mark it carries makes nobody's proof and nothing under it is stopped on one. The
/// tree sweeps keep the `fleet_pids` floor: a dead pane's own reparented shell is the
/// sweep's business, not a mark's.
pub(crate) fn nosignal_pids(procs: &Procs) -> HashSet<u32> {
    let mut out = fleet_pids(procs);
    out.extend(
        procs
            .0
            .iter()
            .filter(|(_, p)| login_shell(p))
            .map(|(&pid, _)| pid),
    );
    out
}

/// The processes still rooted in `dir`, split by who can still claim them. `own` must be
/// PROVED the retiring agent's: a `reparented` process (its launcher is gone — ppid 1, a
/// service manager, a dead group leader) or a descendant of one; anything with a live parent
/// chain the fleet cannot name is `foreign` (an ssh shell, an editor, a tmux session running
/// in the tree) and a retire refuses on it rather than stop it. A live pane's descendant and
/// the caller's own tree are `foreign` whatever their cwd; a zombie counts as neither.
pub fn occupants(procs: &Procs, dir: &str, me: &HashSet<u32>) -> (Vec<Leftover>, Vec<String>) {
    let dir = &real(dir);
    let mut guarded = fleet_pids(procs);
    // A service manager's own is foreign too: a retire must not signal it.
    guarded.extend(
        procs
            .0
            .iter()
            .filter(|(_, p)| p.service.is_some())
            .map(|(&pid, _)| pid),
    );
    let in_dir = |pid: u32| {
        procs
            .0
            .get(&pid)
            .is_some_and(|p| !p.zombie && p.cwd.as_deref().is_some_and(|c| inside(c, dir)))
    };
    // Two passes: the reparented roots, then their in-dir descendants (a leftover's children
    // are not reparented themselves but are part of the same leaked tree).
    let roots: HashSet<u32> = procs
        .0
        .keys()
        .filter(|&&pid| {
            in_dir(pid)
                && !me.contains(&pid)
                && !guarded.contains(&pid)
                && !procs.under_any(pid, &guarded)
                && reparented(procs, pid)
        })
        .copied()
        .collect();
    let (mut own, mut foreign) = (Vec::new(), BTreeSet::new());
    for (&pid, p) in &procs.0 {
        if !in_dir(pid) {
            continue;
        }
        if me.contains(&pid)
            || guarded.contains(&pid)
            || procs.under_any(pid, &guarded)
            || !(roots.contains(&pid) || procs.under_any(pid, &roots))
        {
            foreign.insert(p.name.clone());
        } else {
            own.push(Leftover {
                pid,
                started: p.started,
                command: p.args.clone().unwrap_or_else(|| p.name.clone()),
            });
        }
    }
    own.sort_by_key(|l| l.pid);
    (own, foreign.into_iter().collect())
}

/// Whether `pid`'s own process is unattributed: reparented to init or a user's service
/// manager, or a member of a process group whose leader is dead — the proofs `stray` and the
/// worktree orphans share.
pub fn reparented(procs: &Procs, pid: u32) -> bool {
    let Some(p) = procs.0.get(&pid) else {
        return false;
    };
    let parent = procs.0.get(&p.ppid);
    if p.ppid == 1 || parent.is_some_and(|x| matches!(x.name.as_str(), "systemd" | "launchd")) {
        return true;
    }
    // A dead group leader alone proves nothing — a pipeline's leader exits while the shell
    // that still parents its members lives on. It counts only with the parent gone too.
    p.pgid
        .is_some_and(|g| g != pid && !procs.0.contains_key(&g))
        && parent.is_none_or(|x| x.zombie)
}

/// Whether the live table still shows `pid` as part of an orphan tree: it is reparented itself,
/// or it runs under a reparented process that is itself a proof root in `roots` (#547). Every
/// proof kind `kill` accepts starts from a reparented process, so a proof a same-uid agent
/// forged for a process that is attached to a shell or a pane fails here.
pub fn in_live_orphan_tree(procs: &Procs, roots: &HashSet<u32>, pid: u32) -> bool {
    reparented(procs, pid)
        || procs.under_any(
            pid,
            &roots
                .iter()
                .copied()
                .filter(|&r| reparented(procs, r))
                .collect(),
        )
}

/// The floor for the worktree proofs, as `STRAY_LEADER_MIN`'s: long enough that a process
/// mid-`exec`, its leader gone for a breath, is not caught in the gap.
pub const ORPHAN_MIN: chrono::Duration = STRAY_LEADER_MIN;

/// The floor for `unheld_strays`: an unheld tree may be one a person or an agent made by hand
/// (over ssh, say) and still runs a job in, so a stray there, idle or busy, waits as long as
/// the repository's own worktree sweep does (`--proc-age-min 10`) before it is proved (#366).
pub const UNHELD_MIN: chrono::Duration = chrono::Duration::minutes(10);

/// Whether the same process attempt used no CPU between the two samples. A pid alone never
/// carries evidence across an exec or reuse: the start instant is the attempt's identity.
fn idle_same_attempt(before: &Procs, pid: u32, p: &Proc) -> bool {
    before
        .0
        .get(&pid)
        .is_some_and(|b| b.started.is_some() && b.started == p.started && b.cpu_ms == p.cpu_ms)
}

/// Where a leftover may prove an orphan, and where it may not. `retired` — linked worktrees
/// on disk no up agent is assigned — and `gone` — recorded worktrees no longer on disk — are
/// graves; `live` is every other known worktree (a live agent's, a main checkout, one no
/// spawn produced): a process rooted inside any of them is never proved, even when that
/// worktree nests under a grave's path. `in_deleted` carries the pids `by_worktree` already
/// grouped under a gone root.
pub struct Graves<'a> {
    pub retired: &'a [String],
    pub gone: &'a [String],
    pub live: &'a [String],
    pub in_deleted: &'a HashSet<u32>,
}

/// Orphans a retired or missing worktree left behind, beyond what `stray` and `lock_orphan`
/// prove: a process `reparented` (or whose group leader is dead) whose cwd lies inside a
/// `graves` worktree and that is idle (no CPU between `before` and `procs`) or at least `min`
/// old. `exclude` and anything under the fleet's own names are never proved; neither is a
/// process in a main checkout or a live agent's worktree, and neither is a zombie. `why` is
/// the proof, as `proc.orphaned` reports it.
pub fn worktree_orphans(
    procs: &Procs,
    before: &Procs,
    graves: &Graves<'_>,
    exclude: &HashSet<u32>,
    now: DateTime<Utc>,
    min: chrono::Duration,
) -> HashMap<u32, &'static str> {
    let guarded = fleet_pids(procs);
    let mut out = HashMap::new();
    for (&pid, p) in &procs.0 {
        if p.zombie
            || exclude.contains(&pid)
            || guarded.contains(&pid)
            || procs.under_any(pid, &guarded)
            || !reparented(procs, pid)
        {
            continue;
        }
        let Some(cwd) = p.cwd.as_deref() else {
            continue;
        };
        if graves.live.iter().any(|l| inside(cwd, l)) {
            continue;
        }
        let why = if graves.in_deleted.contains(&pid) || graves.gone.iter().any(|g| inside(cwd, g))
        {
            "worktree gone"
        } else if graves.retired.iter().any(|r| inside(cwd, r)) {
            "worktree retired"
        } else {
            continue;
        };
        let idle = idle_same_attempt(before, pid, p);
        let old = p.started.is_some_and(|s| now - s >= min);
        if idle || old {
            out.insert(pid, why);
        }
    }
    out
}

/// The `why` of a reparented process found inside a worktree an agent still runs: the fleet
/// reports it (#230's leak made visible where the tree lives) but never proves it killable —
/// a live agent's tree is its own business (its agent can still `kill` the stray itself).
/// `doctor` shows it without a kill hint.
pub const LIVE_WHY: &str = "stray in a live worktree";

/// The `why` of a reparented process inside a linked worktree no live agent is assigned and
/// no spawn in flight claims: proved, so `agent-fleet kill` may take it. The tree itself still
/// exists; what is gone is the agent that could clean up after it.
pub const UNHELD_WHY: &str = "stray in an unheld worktree";

/// Strays in `trees` with the proofs `worktree_orphans` applies (`reparented`, idle or `min`
/// old, nobody else's) — except an `UNHELD_WHY` kill proof, which needs `min` age whatever idle
/// says (an unknown start time proves nothing): a job waiting on a browser or the network looks
/// idle between two samples.
fn strays_in(
    procs: &Procs,
    before: &Procs,
    trees: &[String],
    exclude: &HashSet<u32>,
    now: DateTime<Utc>,
    min: chrono::Duration,
    why: &'static str,
) -> HashMap<u32, &'static str> {
    let idle_proves = why != UNHELD_WHY;
    let guarded = fleet_pids(procs);
    let mut out = HashMap::new();
    for (&pid, p) in &procs.0 {
        if p.zombie
            || exclude.contains(&pid)
            || guarded.contains(&pid)
            || procs.under_any(pid, &guarded)
            || !reparented(procs, pid)
            || !p
                .cwd
                .as_deref()
                .is_some_and(|c| trees.iter().any(|t| inside(c, t)))
        {
            continue;
        }
        let idle = idle_same_attempt(before, pid, p);
        let old = p.started.is_some_and(|s| now - s >= min);
        if (idle_proves && idle) || old {
            out.insert(pid, why);
        }
    }
    out
}

/// Whether directory name `dir` is agent `name`'s: the name itself, or the name followed by
/// `-` or `.` (`dv-1`, `dv-1-check`, `dv-1.old`; never `dv-10` or `dv-1x`). The same rule as
/// agent-named cache directories.
pub fn named_for(dir: &str, name: &str) -> bool {
    dir == name
        || dir
            .strip_prefix(name)
            .is_some_and(|rest| rest.starts_with('-') || rest.starts_with('.'))
}

/// The one name among `names` that directory `dir` is named for. Two claimants (`dv-1` and
/// `dv-1-shots` both claim `dv-1-shots-x`) make it nobody's: never guess whose it is.
pub fn owner_name<'a>(dir: &str, names: impl IntoIterator<Item = &'a str>) -> Option<&'a str> {
    let mut m = names.into_iter().filter(|n| named_for(dir, n));
    let one = m.next()?;
    m.next().is_none().then_some(one)
}

/// The linked worktrees under `root` whose directory is named for exactly one of `names` (the
/// live agents on this host): a scratch tree an agent made itself, as `<name>-check`, is held
/// by that agent, never kill ground, until the agent is gone (#317).
pub fn named_worktrees(all: &[(String, bool)], root: &str, names: &[&str]) -> Vec<String> {
    all.iter()
        .filter(|(path, linked)| *linked && inside(path, root) && path != root)
        .filter(|(path, _)| {
            Path::new(path)
                .file_name()
                .and_then(|f| f.to_str())
                .and_then(|dir| owner_name(dir, names.iter().copied()))
                .is_some()
        })
        .map(|(path, _)| path.clone())
        .collect()
}

/// Strays in `trees` — the linked worktrees no live agent holds and no spawn claims — proved
/// killable as `UNHELD_WHY` once it is `UNHELD_MIN` old, idle or not: a job waiting on a
/// browser or the network looks idle between two samples.
pub fn unheld_strays(
    procs: &Procs,
    before: &Procs,
    trees: &[String],
    exclude: &HashSet<u32>,
    now: DateTime<Utc>,
) -> HashMap<u32, &'static str> {
    strays_in(procs, before, trees, exclude, now, UNHELD_MIN, UNHELD_WHY)
}

/// Strays in `trees` — the worktrees up agents are assigned — with the same proofs
/// `worktree_orphans` applies (`reparented`, idle or `min` old, nobody else's): reported, not
/// killed. A `proc.orphaned` with `LIVE_WHY` is what `doctor::killable` skips on purpose.
pub fn live_strays(
    procs: &Procs,
    before: &Procs,
    trees: &[String],
    exclude: &HashSet<u32>,
    now: DateTime<Utc>,
    min: chrono::Duration,
) -> HashMap<u32, &'static str> {
    strays_in(procs, before, trees, exclude, now, min, LIVE_WHY)
}

/// The disk that removing `dir` frees (`tmpdir::Sizes::disk`), measured off the runtime under
/// `BLOCK_MAX`; `None` when part of it could not be read or it took too long.
pub async fn freeable_wait(dir: &Path) -> Option<crate::tmpdir::Sizes> {
    let d = dir.to_path_buf();
    let got = tokio::time::timeout(
        BLOCK_MAX,
        tokio::task::spawn_blocking(move || crate::tmpdir::sizes(&d)),
    )
    .await
    .ok()?
    .ok()?;
    got.exact.then_some(got)
}

/// A byte count in the unit that names it best: `3.6 GB`, `412 MB`, `8 KB`, `120 B`.
pub fn bytes(b: u64) -> String {
    let (n, unit) = if b >= 1_000_000_000 {
        (b as f64 / 1e9, "GB")
    } else if b >= 1_000_000 {
        (b as f64 / 1e6, "MB")
    } else if b >= 1_000 {
        (b as f64 / 1e3, "KB")
    } else {
        return format!("{b} B");
    };
    format!("{n:.1} {unit}")
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::platform::procfs::*;
    use crate::platform::tools::{launchd_units, parse_argvs, ps_argvs};

    #[test]
    fn entry_cased_gives_the_directory_entrys_casing() {
        let d = tempfile::tempdir().unwrap();
        std::fs::create_dir(d.path().join("realwt")).unwrap();
        assert_eq!(entry_cased(d.path(), "REALWT"), "realwt");
        assert_eq!(entry_cased(d.path(), "realwt"), "realwt");
        assert_eq!(entry_cased(d.path(), "gone"), "gone");
        // Two entries differing by case (case-sensitive fs): the exact one wins.
        if std::fs::create_dir(d.path().join("RealWt")).is_ok() {
            assert_eq!(entry_cased(d.path(), "RealWt"), "RealWt");
        }
    }

    #[test]
    fn real_keeps_a_case_sensitive_path_as_it_is() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("Mixed").join("realwt");
        std::fs::create_dir_all(&p).unwrap();
        let p = real(&p.to_string_lossy());
        assert_eq!(real(&p), p);
        assert!(p.ends_with("Mixed/realwt"));
    }

    #[test]
    fn embedded_udids_reads_ids_inside_paths_and_values() {
        let id = "01234567-89ab-cdef-0123-456789abcdef";
        let upper = id.to_ascii_uppercase();
        let found = embedded_udids(&format!(
            "launchd_sim /Devices/{upper}/data/x id={id} no-{upper}0"
        ));
        assert_eq!(found, [id.to_string()].into());
    }

    #[test]
    fn a_scratch_worktree_is_named_for_one_live_agent_or_nobody() {
        assert!(named_for("dv-1", "dv-1"));
        assert!(named_for("dv-1-check", "dv-1"));
        assert!(named_for("dv-1.old", "dv-1"));
        assert!(!named_for("dv-10", "dv-1"));
        assert!(!named_for("dv-1x", "dv-1"));
        assert_eq!(
            owner_name("dv-3976-check", ["dv-3976", "dv-39"]),
            Some("dv-3976")
        );
        // Both `dv-1` and `dv-1-shots` claim it: nobody's.
        assert_eq!(owner_name("dv-1-shots-x", ["dv-1", "dv-1-shots"]), None);
        let all = vec![
            ("/w/repo/dv-3976-check".to_string(), true),
            ("/w/repo/dv-3976".to_string(), true),
            ("/w/repo/dv-39761".to_string(), true),
            ("/w/repo/dv-1-shots-x".to_string(), true),
            ("/w/repo/s-9-check".to_string(), true),
            ("/elsewhere/dv-3976-x".to_string(), true),
            ("/w/repo/dv-3976.main".to_string(), false),
        ];
        assert_eq!(
            named_worktrees(&all, "/w", &["dv-3976", "dv-1", "dv-1-shots"]),
            ["/w/repo/dv-3976-check", "/w/repo/dv-3976"],
            "a gone agent's (s-9), an ambiguous, an outside and a main checkout are not held"
        );
    }

    /// A process table of `(pid, ppid, pgid, name)`.
    pub(crate) fn procs(list: &[(u32, u32, u32, &str)]) -> Procs {
        Procs(
            list.iter()
                .map(|&(pid, ppid, pgid, name)| {
                    (
                        pid,
                        Proc {
                            start: None,
                            ppid,
                            cpu_ms: 0,
                            rss_kb: 0,
                            name: name.into(),
                            cwd: None,
                            deleted: false,
                            args: None,
                            started: None,
                            pgid: Some(pgid),
                            sid: None,
                            zombie: false,
                            service: None,
                        },
                    )
                })
                .collect(),
        )
    }

    #[test]
    fn under_walks_the_parent_chain() {
        // herdr(1) → shell(10) → claude(11); stray claude(20); host(30) → devin(31)
        let t = procs(&[
            (1, 0, 1, "herdr"),
            (10, 1, 1, "zsh"),
            (11, 10, 10, "claude"),
            (20, 0, 20, "claude"),
            (30, 0, 30, "agent-fleet"),
            (31, 30, 30, "devin"),
        ]);
        assert!(t.under(11, "herdr"));
        assert!(!t.under(20, "herdr"));
        assert!(!t.under(11, "agent-fleet"));
        assert!(t.under(31, "agent-fleet"));
        assert!(!t.under(999, "herdr"));
    }

    #[test]
    fn a_live_keep_covers_its_process_and_whole_subtree() {
        let now = Utc::now();
        let started = now - chrono::Duration::minutes(5);
        let mut t = procs(&[
            (60, 1, 60, "server"),
            (61, 60, 60, "worker"),
            (62, 60, 60, "elsewhere"),
        ]);
        for (pid, cwd) in [(60, "/repo"), (61, "/repo/backend"), (62, "/elsewhere")] {
            let p = t.0.get_mut(&pid).unwrap();
            p.started = Some(started + chrono::Duration::minutes(1));
            p.cwd = Some(cwd.into());
        }
        t.0.get_mut(&60).unwrap().started = Some(started);
        let mut s = crate::state::State::default();
        s.insert_test_keep(crate::state::Kept {
            start: None,
            host: "h".into(),
            pid: 60,
            agent: "agent:h/s/a".into(),
            by: "agent:h/s/a".into(),
            why: "review server".into(),
            until: Some(now + chrono::Duration::hours(1)),
            started,
            cwd: Some("/repo".into()),
            since: started,
        });
        assert!(keep_covers(&s, &t, "h", 60, now));
        assert!(keep_covers(&s, &t, "h", 61, now), "descendant");
        assert!(
            keep_covers(&s, &t, "h", 62, now),
            "a descendant outside the kept process cwd tree is covered too"
        );
        t.0.get_mut(&60).unwrap().started = Some(now);
        assert!(
            !keep_covers(&s, &t, "h", 61, now),
            "a reused keep pid covers nothing"
        );
    }

    #[test]
    fn a_kept_subtree_drops_a_live_tree_proof_whatever_the_descendants_cwd() {
        let now = Utc::now();
        let started = now - chrono::Duration::hours(1);
        let mut t = procs(&[
            (60, 1, 60, "bash"),
            (61, 60, 60, "sh"),
            (62, 61, 62, "sh"),
            (70, 1, 70, "unrelated"),
        ]);
        for (pid, cwd) in [
            (60, "/wt/live"),
            (61, "/wt/live"),
            (62, "/"),
            (70, "/wt/live"),
        ] {
            let p = t.0.get_mut(&pid).unwrap();
            p.started = Some(started + chrono::Duration::minutes(1));
            p.cwd = Some(cwd.into());
        }
        t.0.get_mut(&60).unwrap().started = Some(started);
        let before = Procs(t.0.iter().map(|(&k, v)| (k, v.clone())).collect());
        let mut s = crate::state::State::default();
        s.insert_test_keep(crate::state::Kept {
            start: None,
            host: "h".into(),
            pid: 60,
            agent: "agent:h/s/a".into(),
            by: "agent:h/s/a".into(),
            why: "ui run".into(),
            until: Some(now + chrono::Duration::hours(1)),
            started,
            cwd: Some("/wt/live".into()),
            since: started,
        });
        let trees = vec!["/wt/live".to_string()];
        let mut proved: HashMap<u32, String> =
            live_strays(&t, &before, &trees, &HashSet::new(), now, ORPHAN_MIN)
                .into_iter()
                .map(|(pid, why)| (pid, why.to_string()))
                .collect();
        assert_eq!(
            proved.keys().copied().collect::<BTreeSet<_>>(),
            [60, 70].into_iter().collect()
        );
        let serviced = finalize_orphan_proofs(&s, &t, "h", &mut proved, now);
        assert!(serviced.is_empty());
        assert_eq!(
            proved.keys().copied().collect::<BTreeSet<_>>(),
            [70].into_iter().collect(),
            "only the unrelated stray keeps its proof: {proved:?}"
        );
    }

    #[test]
    fn a_kept_subtree_drops_an_unheld_tree_proof_whatever_the_descendants_cwd() {
        let now = Utc::now();
        let started = now - chrono::Duration::hours(1);
        let mut t = procs(&[
            (60, 1, 60, "bash"),
            (61, 60, 60, "sh"),
            (62, 61, 62, "sh"),
            (70, 1, 70, "unrelated"),
        ]);
        for (pid, cwd) in [
            (60, "/wt/free"),
            (61, "/wt/free"),
            (62, "/"),
            (70, "/wt/free"),
        ] {
            let p = t.0.get_mut(&pid).unwrap();
            p.started = Some(started + chrono::Duration::minutes(1));
            p.cwd = Some(cwd.into());
        }
        t.0.get_mut(&60).unwrap().started = Some(started);
        let before = Procs(t.0.iter().map(|(&k, v)| (k, v.clone())).collect());
        let mut s = crate::state::State::default();
        s.insert_test_keep(crate::state::Kept {
            start: None,
            host: "h".into(),
            pid: 60,
            agent: "agent:h/s/a".into(),
            by: "agent:h/s/a".into(),
            why: "ui run".into(),
            until: Some(now + chrono::Duration::hours(1)),
            started,
            cwd: Some("/wt/free".into()),
            since: started,
        });
        let trees = vec!["/wt/free".to_string()];
        let mut proved: HashMap<u32, String> =
            unheld_strays(&t, &before, &trees, &HashSet::new(), now)
                .into_iter()
                .map(|(pid, why)| (pid, why.to_string()))
                .collect();
        assert_eq!(
            proved.keys().copied().collect::<BTreeSet<_>>(),
            [60, 70].into_iter().collect()
        );
        let serviced = finalize_orphan_proofs(&s, &t, "h", &mut proved, now);
        assert!(serviced.is_empty());
        assert_eq!(
            proved.keys().copied().collect::<BTreeSet<_>>(),
            [70].into_iter().collect(),
            "only the unrelated stray keeps its proof: {proved:?}"
        );
    }

    /// A main checkout `co` with the linked trees `theirs`, which a person made, and `ours`, on
    /// record as an agent's, and a folder that is in no project.
    fn project() -> (tempfile::TempDir, std::path::PathBuf) {
        let d = tempfile::tempdir().unwrap();
        let root = d.path().canonicalize().unwrap();
        let git = |args: &[&str]| {
            let mut c = std::process::Command::new("git");
            c.arg("-C").arg(root.join("co"));
            c.args(["-c", "user.name=t", "-c", "user.email=t@example.com"]);
            assert!(c.args(args).status().unwrap().success(), "{args:?}");
        };
        for dir in ["co/src", "elsewhere"] {
            std::fs::create_dir_all(root.join(dir)).unwrap();
        }
        git(&["init", "-q"]);
        git(&["commit", "-q", "--allow-empty", "-m", "a"]);
        for name in ["theirs", "ours"] {
            let tree = root.join(name).display().to_string();
            git(&["worktree", "add", "-q", "-b", name, &tree]);
        }
        assert!(crate::born::record(&crate::born::Birth {
            path: root.join("ours").display().to_string(),
            agent: "agent:h/s/dv-1".into(),
            session: None,
            task: None,
            at: Utc::now() - chrono::Duration::minutes(10),
            command: None,
        }));
        (d, root)
    }

    /// Whether what started five minutes ago in `at`, which is `deleted`, counts as older.
    fn older_in(at: &Path, deleted: bool) -> bool {
        let mut p = proc(1, 0, &at.display().to_string(), deleted);
        p.started = Some(Utc::now() - chrono::Duration::minutes(5));
        before_fleet(&Procs(HashMap::from([(60, p)])), 60)
    }

    /// (h) of #2968: it started after the fleet came, and before the person connected the project.
    #[test]
    fn a_program_from_before_its_project_was_connected_is_the_persons() {
        use crate::connected_since::tests as projects;
        let (_d, root) = project();
        let _line = crate::since::tests::fleet_was_first();
        let theirs = ["co", "co/src", "theirs"];
        {
            // Connected an hour ago: it started later.
            let _list = projects::connected(&root.join("co"), -1);
            assert!(!theirs.iter().any(|at| older_in(&root.join(at), false)));
        }
        let _list = projects::connected(&root.join("co"), 1);
        for at in theirs {
            assert!(older_in(&root.join(at), false), "{at}");
        }
        assert!(!older_in(&root.join("elsewhere"), false), "in no project");
        let mut p = proc(1, 0, "/", false);
        p.cwd = None;
        p.started = Some(Utc::now());
        let table = Procs(HashMap::from([(60, p)]));
        assert!(before_fleet(&table, 60), "nobody can say where it runs");
    }

    /// The disk is full, say, and no host could write since when. Whoever asks for the stop, with
    /// the ground of the host or without, hears that it stays.
    #[test]
    fn a_program_in_a_project_connected_and_not_noted_yet_stays() {
        use crate::connected_since::tests::not_noted;
        let (_d, root) = project();
        let _line = crate::since::tests::fleet_was_first();
        for connected in [true, false] {
            let co = root.join("co");
            let all = [&*co];
            let _list = not_noted(Some(&all[..usize::from(connected)]));
            for at in ["co", "co/src", "theirs"] {
                assert_eq!(older_in(&root.join(at), false), connected, "{at}");
            }
            assert_eq!(older_in(&root.join("never-seen"), true), connected);
            for at in ["ours", "elsewhere"] {
                assert!(!older_in(&root.join(at), false), "{at}");
            }
        }
    }

    /// Else the dev server of an agent that worked there before would run for ever.
    #[test]
    fn what_an_agent_left_in_its_own_tree_still_goes_after_the_project_is_connected() {
        use crate::connected_since::tests as projects;
        let (_d, root) = project();
        let _line = crate::since::tests::fleet_was_first();
        let _list = projects::connected(&root.join("co"), 1);
        assert!(!older_in(&root.join("ours"), false));
        // Its folder was deleted by hand: git still has the record, by the old path.
        std::fs::remove_dir_all(root.join("ours")).unwrap();
        assert!(!older_in(&root.join("ours/web"), true));
        // Another tree was made at that path since: its record says nothing of this program.
        let gd = root.join("co/.git/worktrees/ours");
        let mut later = birth(&gd).unwrap();
        later.at = Utc::now();
        std::fs::write(gd.join(BIRTH), serde_json::to_vec(&later).unwrap()).unwrap();
        assert!(older_in(&root.join("ours/web"), true));
    }

    #[test]
    fn in_a_deleted_folder_a_program_goes_by_the_record_and_else_by_the_latest_connection() {
        use crate::connected_since::{List, When, tests as projects};
        let (_d, root) = project();
        let _line = crate::since::tests::fleet_was_first();
        std::fs::remove_dir_all(root.join("theirs")).unwrap();
        let at = |hours| When::Later {
            time: Utc::now() + chrono::Duration::hours(hours),
        };
        let other = root.join("other");
        std::fs::create_dir_all(other.join(".git")).unwrap();
        for (when, known) in [(at(1), true), (at(-1), false), (When::FromStart, false)] {
            let all = [
                projects::project(&root.join("co"), "acme/a", when),
                projects::project(&other, "acme/b", at(1)),
            ];
            let _list = projects::pretend(List::Known(all.into()));
            assert_eq!(older_in(&root.join("theirs"), true), known, "{when:?}");
            assert!(older_in(&root.join("never-seen"), true), "no record of it");
        }
    }

    #[test]
    fn with_no_project_connected_later_every_program_goes_by_the_computers_time() {
        use crate::connected_since::{List, When, tests as projects};
        let (_d, root) = project();
        let start = projects::project(&root.join("co"), "acme/a", When::FromStart);
        let away = projects::project(&root.join("co"), "acme/a", When::Away);
        for list in [
            List::NoFile,
            List::Known(Default::default()),
            List::Known([start].into()),
            List::Known([away].into()),
        ] {
            let _list = projects::pretend(list);
            for old in [false, true] {
                let _line = match old {
                    true => crate::since::tests::fleet_comes_later(),
                    false => crate::since::tests::fleet_was_first(),
                };
                for at in ["co", "theirs", "ours", "elsewhere"] {
                    assert_eq!(older_in(&root.join(at), false), old, "{at}");
                }
                assert_eq!(older_in(&root.join("gone"), true), old);
            }
        }
    }

    /// Who wants it stopped hears so in words, at once, and it runs on.
    #[tokio::test]
    async fn a_stop_refuses_a_program_from_before_its_project_and_does_not_wait() {
        let (_d, root) = project();
        let _line = crate::since::tests::fleet_was_first();
        let _list = crate::connected_since::tests::connected(&root.join("co"), 1);
        let tree = root.join("theirs");
        let mut child = std::process::Command::new("sleep")
            .arg("60")
            .current_dir(&tree)
            .spawn()
            .unwrap();
        let pid = child.id();
        let s = crate::state::State::default();
        let kept = |t: &Procs, pid: u32| keep_covers_for_automation(&s, t, "h", pid, Utc::now());
        let them = [Leftover {
            pid,
            started: Procs::read().0[&pid].started,
            command: "sleep".into(),
        }];
        let begun = std::time::Instant::now();
        let grace = std::time::Duration::from_secs(30);
        let by_id = stop_identified_guarded(&them, grace, &kept).await;
        let in_tree = stop_guarded(&them, &tree.display().to_string(), grace, &kept).await;
        let runs = child.try_wait().unwrap().is_none();
        child.kill().unwrap();
        child.wait().unwrap();
        assert!(runs && begun.elapsed() < grace);
        for said in [by_id, in_tree] {
            let said = said.unwrap_err();
            assert!(said.contains(&format!("pid {pid}")), "{said}");
        }
    }

    #[test]
    fn an_expired_keep_record_does_not_spare_its_proof() {
        let now = Utc::now();
        let started = now - chrono::Duration::minutes(5);
        let t = procs(&[(60, 1, 60, "worker")]);
        let mut s = crate::state::State::default();
        s.insert_test_keep(crate::state::Kept {
            start: None,
            host: "h".into(),
            pid: 60,
            agent: "agent:h/s/a".into(),
            by: "agent:h/s/a".into(),
            why: "ui run".into(),
            until: Some(now - chrono::Duration::minutes(1)),
            started,
            cwd: None,
            since: started,
        });
        let mut proved = HashMap::from([(60, "orphan".to_string())]);
        spare_kept(&s, &t, "h", &mut proved, now);
        assert!(
            proved.contains_key(&60),
            "expired keep spared it: {proved:?}"
        );
    }

    #[test]
    fn a_dead_kept_process_covers_no_descendant() {
        let now = Utc::now();
        let started = now - chrono::Duration::minutes(5);
        let mut t = procs(&[(61, 60, 60, "worker")]);
        let child = t.0.get_mut(&61).unwrap();
        child.started = Some(started + chrono::Duration::minutes(1));
        child.cwd = Some("/".into());
        let mut s = crate::state::State::default();
        s.insert_test_keep(crate::state::Kept {
            start: None,
            host: "h".into(),
            pid: 60,
            agent: "agent:h/s/a".into(),
            by: "agent:h/s/a".into(),
            why: "ui run".into(),
            until: Some(now + chrono::Duration::hours(1)),
            started,
            cwd: Some("/wt/live".into()),
            since: started,
        });
        assert!(!keep_covers(&s, &t, "h", 61, now));
        assert!(!keep_covers_for_automation(&s, &t, "h", 61, now));
        let mut proved = HashMap::from([(61, "stray in a live worktree".to_string())]);
        spare_kept(&s, &t, "h", &mut proved, now);
        assert_eq!(
            proved.keys().copied().collect::<Vec<_>>(),
            vec![61],
            "a dead kept process covers nothing: {proved:?}"
        );
    }

    #[test]
    fn a_program_from_before_the_fleet_is_no_orphan_and_is_spared_by_every_stop() {
        let mut t = procs(&[(50, 1, 50, "server"), (60, 1, 60, "later")]);
        let now = Utc::now();
        t.0.get_mut(&50).unwrap().started = Some(now - chrono::Duration::hours(2));
        t.0.get_mut(&60).unwrap().started = Some(now);
        let s = crate::state::State::default();
        let proved = || HashMap::from([(50, "x".to_string()), (60, "x".to_string())]);
        let _line = crate::since::tests::fleet_was_first();
        let mut left = proved();
        finalize_orphan_proofs(&s, &t, "h", &mut left, now);
        assert_eq!(left.into_keys().collect::<Vec<_>>(), [60]);
        for (pid, old) in [(50, true), (60, false)] {
            assert_eq!(keep_covers_for_automation(&s, &t, "h", pid, now), old);
            assert_eq!(
                keep_protected_except(&s, &t, "h", pid, now, "agent:h/s/a"),
                old
            );
        }
        t.0.get_mut(&60).unwrap().started = None;
        assert!(before_fleet(&t, 60), "a start nobody can read");
        t.0.get_mut(&60).unwrap().started = Some(now);
        let _line = crate::since::tests::pretend(crate::since::Line::Unknown("x".into()));
        let mut left = proved();
        finalize_orphan_proofs(&s, &t, "h", &mut left, now);
        assert!(left.is_empty(), "a line nobody can read: {left:?}");
        assert!(keep_covers_for_automation(&s, &t, "h", 60, now));
    }

    #[test]
    fn finalize_orphan_proofs_descends_before_it_spares_a_kept_process() {
        let now = Utc::now();
        let root_started = now - chrono::Duration::hours(2);
        let child_started = now - chrono::Duration::hours(1);
        let kept_started = now - chrono::Duration::minutes(30);
        let mut t = procs(&[
            (50, 1, 50, "root"),
            (60, 50, 60, "bash"),
            (61, 60, 60, "worker"),
        ]);
        for (pid, started) in [(50, root_started), (60, kept_started), (61, child_started)] {
            let p = t.0.get_mut(&pid).unwrap();
            p.started = Some(started);
            p.cwd = Some("/wt/free".into());
        }
        t.0.get_mut(&61).unwrap().cwd = Some("/".into());
        let mut s = crate::state::State::default();
        s.insert_test_keep(crate::state::Kept {
            start: None,
            host: "h".into(),
            pid: 60,
            agent: "agent:h/s/a".into(),
            by: "agent:h/s/a".into(),
            why: "ui run".into(),
            until: Some(now + chrono::Duration::hours(1)),
            started: kept_started,
            cwd: Some("/wt/free".into()),
            since: kept_started,
        });
        let mut proved = HashMap::from([(50, "stray in an unheld worktree".to_string())]);
        let serviced = finalize_orphan_proofs(&s, &t, "h", &mut proved, now);
        assert!(serviced.is_empty());
        assert_eq!(
            proved.keys().copied().collect::<BTreeSet<_>>(),
            [50, 61].into_iter().collect(),
            "the kept pid is spared after its inherited proof descends: {proved:?}"
        );
    }

    #[test]
    fn an_until_less_keep_of_a_down_owner_still_spares_automatic_proof() {
        let now = Utc::now();
        let started = now - chrono::Duration::minutes(5);
        let mut t = procs(&[(60, 1, 60, "server"), (61, 60, 60, "worker")]);
        t.0.get_mut(&60).unwrap().started = Some(started);
        let child = t.0.get_mut(&61).unwrap();
        child.started = Some(started + chrono::Duration::minutes(1));
        child.cwd = Some("/".into());
        let mut s = crate::state::State::default();
        s.agents.insert_away(
            "agent:h/s/a".into(),
            now - crate::state::KEEP_DOWN_GRACE - chrono::Duration::seconds(1),
        );
        s.insert_test_keep(crate::state::Kept {
            start: None,
            host: "h".into(),
            pid: 60,
            agent: "agent:h/s/a".into(),
            by: "agent:h/s/a".into(),
            why: "ui run".into(),
            until: None,
            started,
            cwd: Some("/wt/free".into()),
            since: started,
        });
        assert!(
            !keep_covers(&s, &t, "h", 61, now),
            "an owner down past the grace lapses the keep itself"
        );
        assert!(
            keep_covers_for_automation(&s, &t, "h", 61, now),
            "automation does not use the owner being down as license"
        );
        let mut proved = HashMap::from([(61, "stray in an unheld worktree".to_string())]);
        spare_kept(&s, &t, "h", &mut proved, now);
        assert!(proved.is_empty(), "automation cover: {proved:?}");
    }

    #[test]
    fn an_empty_or_cwdless_process_table_is_no_absence_proof() {
        assert!(!clear_safe(&Procs::default()));
        let mut t = procs(&[(60, 1, 60, "server")]);
        assert!(
            !clear_safe(&t),
            "a table whose cwds all failed to read is broken evidence"
        );
        t.0.get_mut(&60).unwrap().cwd = Some("/repo".into());
        assert!(clear_safe(&t));
    }

    #[test]
    fn a_descendant_keep_cover_does_not_depend_on_cwd() {
        let now = Utc::now();
        let started = now - chrono::Duration::minutes(5);
        let mut t = procs(&[(60, 1, 60, "server"), (61, 60, 60, "worker")]);
        t.0.get_mut(&60).unwrap().started = Some(started);
        t.0.get_mut(&60).unwrap().cwd = Some("/repo".into());
        let child = t.0.get_mut(&61).unwrap();
        child.started = Some(started + chrono::Duration::minutes(1));
        child.cwd = None;
        let mut s = crate::state::State::default();
        s.insert_test_keep(crate::state::Kept {
            start: None,
            host: "h".into(),
            pid: 60,
            agent: "agent:h/s/a".into(),
            by: "agent:h/s/a".into(),
            why: "review server".into(),
            until: Some(now + chrono::Duration::hours(1)),
            started,
            cwd: Some("/repo".into()),
            since: started,
        });
        assert!(
            keep_covers(&s, &t, "h", 61, now),
            "an unreadable cwd cannot disprove descent"
        );
        t.0.get_mut(&61).unwrap().cwd = Some("/elsewhere".into());
        assert!(
            keep_covers(&s, &t, "h", 61, now),
            "a readable cwd outside the kept process tree does not either"
        );
        t.0.get_mut(&61).unwrap().ppid = 1;
        assert!(
            !keep_covers(&s, &t, "h", 61, now),
            "no descent from the kept process means no cover"
        );
    }

    #[test]
    fn a_stop_exempts_only_the_retiring_agents_own_cover() {
        let now = Utc::now();
        let started = now - chrono::Duration::minutes(5);
        let mut t = procs(&[(60, 1, 60, "server"), (61, 60, 60, "worker")]);
        t.0.get_mut(&60).unwrap().started = Some(started);
        t.0.get_mut(&60).unwrap().cwd = Some("/repo".into());
        let child_started = started + chrono::Duration::minutes(1);
        let child = t.0.get_mut(&61).unwrap();
        child.started = Some(child_started);
        child.cwd = Some("/repo/backend".into());
        let keep = |pid: u32, agent: &str, started| crate::state::Kept {
            start: None,
            host: "h".into(),
            pid,
            agent: agent.into(),
            by: agent.into(),
            why: "review server".into(),
            until: Some(now + chrono::Duration::hours(1)),
            started,
            cwd: Some("/repo".into()),
            since: started,
        };
        let mut s = crate::state::State::default();
        s.insert_test_keep(keep(60, "agent:h/s/other", started));
        s.insert_test_keep(keep(61, "agent:h/s/retiring", child_started));
        assert!(
            keep_protected_except(&s, &t, "h", 61, now, "agent:h/s/retiring"),
            "the other owner's ancestor cover still protects it"
        );
        assert!(
            keep_protected_except(&s, &t, "h", 61, now, "agent:h/s/other"),
            "the direct keep of the owner not retiring still protects it"
        );
        let mut own = crate::state::State::default();
        own.insert_test_keep(keep(61, "agent:h/s/retiring", child_started));
        assert!(
            !keep_protected_except(&own, &t, "h", 61, now, "agent:h/s/retiring"),
            "the retiring agent's own keep ends with its retire"
        );
        assert!(
            keep_protected_except(&own, &t, "h", 61, now, ""),
            "a tree cleanup that retires no agent honors the same keep"
        );
    }

    /// A person's own capture, its shell long closed, and no fleet origin: no proof at all.
    /// `xcodebuild` in the same shape is proved as before.
    #[test]
    fn an_orphaned_idevicesyslog_gets_no_proof_from_its_name() {
        let now = Utc::now();
        let mut t = procs(&[(70, 1, 69, "idevicesyslog"), (80, 1, 79, "xcodebuild")]);
        for p in t.0.values_mut() {
            p.started = Some(now - chrono::Duration::hours(3));
            p.args = Some("tool -u 00008030-000000000000002E".into());
        }
        assert_eq!(stray(&t, 70, Some(&HashSet::new()), now), None);
        assert!(!may_be_stray(&t.0[&70]));
        assert_eq!(stray(&t, 80, None, now), Some("group leader dead"));
        // In one group with it, it is that group's live job.
        t.0.get_mut(&70).unwrap().pgid = Some(79);
        assert_eq!(stray(&t, 80, None, now), None);
    }

    #[test]
    fn a_tool_whose_group_leader_is_dead_is_a_stray() {
        // The owner (pgid 45872) died nine minutes ago; its java driver sits under init in
        // the dead group on a still-booted sim — too young and too attached for the
        // device-gone proof, orphaned all the same.
        let now = Utc::now();
        let tool = |_pid, ppid, pgid, name: &str, args: &str, m: i64| Proc {
            start: None,
            ppid,
            cpu_ms: 0,
            rss_kb: 0,
            name: name.into(),
            cwd: None,
            deleted: false,
            args: Some(args.into()),
            started: Some(now - chrono::Duration::minutes(m)),
            pgid: Some(pgid),
            sid: None,
            zombie: false,
            service: None,
        };
        let mut t = procs(&[
            (65813, 1, 45872, "java"),
            (555, 1, 555, "zsh"),
            (666, 1, 555, "maestro"),
        ]);
        {
            let j = t.0.get_mut(&65813).unwrap();
            j.args = Some(
                "java -classpath /u/.maestro/lib/maestro-cli.jar maestro.cli.AppKt test flow.yaml"
                    .into(),
            );
            j.started = Some(now - chrono::Duration::minutes(9));
        }
        t.0.get_mut(&666).unwrap().started = Some(now - chrono::Duration::minutes(30));
        let live: HashSet<String> = HashSet::new();
        // Maestro runs as `java`: its args name it, and the dead leader proves it.
        assert_eq!(
            stray(&t, 65813, Some(&live), now),
            Some("group leader dead")
        );
        // A plain java in the same dead group is nobody's device tool.
        t.0.insert(
            65814,
            tool(65814, 1, 45872, "java", "java -jar something.jar", 9),
        );
        assert_eq!(
            stray(&t, 65814, Some(&live), now),
            None,
            "java is a tool only when maestro's args say so"
        );
        t.0.remove(&65814); // a live non-tool member would now shield the group (#157)
        let s = |pid, min, table: &Procs| {
            let p = tool(pid, 1, 45872, "xcodebuild", "xcodebuild test", min);
            let mut t = Procs(table.0.clone());
            t.0.insert(pid, p);
            stray(&t, pid, Some(&live), now)
        };
        assert_eq!(s(70001, 9, &t), Some("group leader dead"));
        // Each condition on its own is no proof.
        assert_eq!(s(70001, 1, &t), None, "younger than the floor");
        assert_eq!(
            stray(&t, 666, Some(&live), now),
            None,
            "leader 666 alive (somebody's own terminal run)"
        );
        assert_eq!(
            stray(&t, 555, Some(&live), now),
            None,
            "zsh is no device tool"
        );
        // A child of a proved member is `descendants`' work, not `stray`'s.
        let mut t2 = Procs(t.0.clone());
        t2.0.insert(
            67397,
            tool(67397, 65813, 45872, "xcodebuild", "xcodebuild test", 9),
        );
        assert_eq!(stray(&t2, 67397, Some(&live), now), None, "ppid ≠ 1");
        // The leader may name itself: a tool that leads its own group has a live leader.
        let t3 = procs(&[(1, 1, 1, "xcodebuild")]);
        let p = tool(7, 1, 7, "xcodebuild", "xcodebuild test", 9);
        let mut t3 = Procs(t3.0.clone());
        t3.0.insert(7, p);
        assert_eq!(stray(&t3, 7, Some(&live), now), None, "it is the leader");
        // No device list needed for this proof.
        let t4 = procs(&[(1, 1, 1, "xcodebuild")]);
        let p = tool(7, 1, 45872, "xcodebuild", "xcodebuild test", 9);
        let mut t4 = Procs(t4.0.clone());
        t4.0.insert(7, p);
        assert_eq!(stray(&t4, 7, None, now), Some("group leader dead"));
        // #157: a live make in the dead leader's group means the job runs on.
        let mut t5 = Procs(t4.0.clone());
        t5.0.insert(8, tool(8, 1, 45872, "make", "make release-gate", 9));
        assert_eq!(stray(&t5, 7, None, now), None, "live group member");
        t5.0.get_mut(&8).unwrap().zombie = true;
        assert_eq!(stray(&t5, 7, None, now), Some("group leader dead"));
    }

    #[test]
    fn a_reparented_tool_whose_device_is_gone_is_a_stray() {
        let now = Utc::now();
        let dev = "ABCDEF01-2345-6789-ABCD-EF0123456789";
        // Each tool leads its own live group, so only the device-gone proof can fire.
        let proc = |pid, ppid, name: &str, args: &str, h: i64| {
            let mut t = procs(&[(pid, 1, pid, name)]);
            let p = t.0.get_mut(&pid).unwrap();
            p.ppid = ppid;
            p.args = Some(args.into());
            p.started = Some(now - chrono::Duration::hours(h));
            t
        };
        let live: HashSet<String> = HashSet::new();
        let x = format!(
            "xcodebuild -destination id={dev} test-without-building -xctestrun /w/.build/wda/x.xctestrun"
        );
        // All conditions met: ppid 1, a known tool, leader alive, older than STRAY_MIN,
        // device gone.
        let t = proc(9, 1, "xcodebuild", &x, 3);
        assert_eq!(stray(&t, 9, Some(&live), now), Some("device gone"));
        // Each one missing is no proof.
        let t = proc(9, 42, "xcodebuild", &x, 3);
        assert_eq!(stray(&t, 9, Some(&live), now), None, "ppid ≠ 1");
        let t = proc(9, 1, "zsh", "zsh", 3);
        assert_eq!(stray(&t, 9, Some(&live), now), None, "not a tool");
        let t = proc(9, 1, "xcodebuild", &x, 1);
        assert_eq!(stray(&t, 9, Some(&live), now), None, "too young");
        let live: HashSet<String> = [dev.to_string()].into_iter().collect();
        let t = proc(9, 1, "xcodebuild", &x, 3);
        assert_eq!(stray(&t, 9, Some(&live), now), None, "device there");
        // The toolchain that cannot answer proves nothing this way.
        let live: HashSet<String> = HashSet::new();
        let t = proc(9, 1, "xcodebuild", &x, 3);
        assert_eq!(stray(&t, 9, None, now), None, "no list, no proof");
        let t = proc(9, 1, "xcodebuild", "xcodebuild build -scheme app", 3);
        assert_eq!(
            stray(&t, 9, Some(&live), now),
            None,
            "no device named is no proof"
        );
        // `simctl` takes its device positionally; `log stream` is a tool only by its args.
        let boot = format!("simctl bootstatus {dev} -b");
        let t = proc(9, 1, "simctl", &boot, 3);
        assert_eq!(stray(&t, 9, Some(&live), now), Some("device gone"));
        let stream = format!("log stream --device {dev}");
        let t = proc(9, 1, "log", &stream, 3);
        assert_eq!(stray(&t, 9, Some(&live), now), Some("device gone"));
        let t = proc(9, 1, "log", "log show", 3);
        assert_eq!(stray(&t, 9, Some(&live), now), None);
        let t = proc(
            9,
            1,
            "WebDriverAgentRunner-Runner",
            "WebDriverAgentRunner-Runner -XCTest",
            3,
        );
        assert_eq!(
            stray(&t, 9, Some(&live), now),
            None,
            "the runner names no UDID to check"
        );
    }

    #[test]
    fn orphans_sweep_their_descendants() {
        let t = procs(&[
            (10, 1, 10, "java"),
            (11, 10, 10, "xcodebuild"),
            (12, 11, 12, "runner"), // a grandchild, another group
            (13, 11, 13, "agent-fleet"),
            (14, 13, 14, "node"),
            (20, 1, 20, "zsh"),
            (21, 20, 20, "vim"),
        ]);
        let mut proved: HashMap<u32, String> = [(10, "w".to_string())].into_iter().collect();
        descendants(&t, &mut proved);
        let mut keys: Vec<u32> = proved.keys().copied().collect();
        keys.sort();
        assert_eq!(keys, vec![10, 11, 12]);
        assert_eq!(proved[&12], "w", "a descendant inherits its root's why");
    }

    #[test]
    fn stat_line_with_a_tricky_name() {
        let s = "42 (a) b (c)) S 7 42 42 0 -1 4194560 100 0 0 0 150 50 10 5 20 0 3 0 1000 9000 512 rest";
        assert_eq!(
            parse_stat(s).map(|t| (t.0, t.1, t.2, t.3, t.4)),
            Some((7, 215, 512, 1000, 42))
        );
        assert_eq!(parse_stat("garbage"), None);
    }

    #[test]
    fn a_zombie_is_read_off_the_state_column_or_proc_stat() {
        let t = parse_ps(
            "  5  1  5  0  0:00.00 Sat Nov 15 20:00:01 2025 Z+ (bun)\n\
             \x20 6  1  6  9  0:01.00 Sat Nov 15 20:00:01 2025 Ss /bin/zsh\n",
        );
        assert!(t[&5].zombie && !t[&6].zombie);
        assert!(stat_zombie("73288 (bun test) Z 60953 1 1 0"));
        assert!(!stat_zombie("7 (a) b) S 1 1 1 0") && !stat_zombie("garbage"));
    }

    #[test]
    fn a_crashpad_handler_is_held_while_the_browser_it_was_started_for_lives() {
        let app = "/Applications/Google Chrome.app/Contents";
        let pad = format!(
            "{app}/Frameworks/G.framework/Helpers/chrome_crashpad_handler --monitor-self --database=/Users/u/Library/Application Support/Google/Chrome/Crashpad"
        );
        let s = format!(
            "    1      0      1  12345   0:05.50 Sat Nov 15 10:00:01 2025 S /sbin/launchd\n\
             \x20 600      1    600   2048   0:01.00 Sat Nov 15 18:00:02 2025 S {pad}\n\
             \x20 601      1    601   2048   0:01.00 Sat Nov 15 12:00:02 2025 S {pad}\n\
             \x20 602      1    602   2048   0:01.00 Sat Nov 15 18:00:03 2025 S /opt/google/chrome/chrome_crashpad_handler --database=/h/.config/google-chrome/Crash Reports\n\
             \x20 700     50    700   2048   0:01.00 Sat Nov 15 18:00:01 2025 S {app}/MacOS/Google Chrome --user-data-dir=/h/.cache/dv-1-shots/profile --headless\n\
             \x20 701    700    700   2048   0:01.00 Sat Nov 15 18:00:02 2025 S {app}/Frameworks/G.framework/Helpers/Google Chrome Helper (Renderer).app/Contents/MacOS/Google Chrome Helper (Renderer) --type=renderer\n\
             \x20 800     50    800   2048   0:01.00 Sat Nov 15 18:00:01 2025 S node /x/chrome-devtools-mcp/build/index.js\n"
        );
        let left = |procs: &Procs| {
            let mut p: HashMap<u32, String> =
                [600, 601, 602].map(|p| (p, "dead".to_string())).into();
            spare_detached(procs, &mut p);
            let mut v: Vec<u32> = p.into_keys().collect();
            v.sort_unstable();
            v
        };
        let procs = Procs(parse_ps(&s));
        assert_eq!(
            left(&procs),
            [601, 602],
            "600 is the live Chrome's; 601 outlived an earlier Chrome; no Linux Chrome runs"
        );
        assert!(fleet_pids(&procs).contains(&600) && !fleet_pids(&procs).contains(&601));
        // Its Chrome gone, the handler is an ordinary orphan again (helpers do not hold it).
        let gone: String = s
            .lines()
            .filter(|l| !l.contains(" 700 "))
            .map(|l| format!("{l}\n"))
            .collect();
        assert_eq!(left(&Procs(parse_ps(&gone))), [600, 601, 602]);
    }

    #[test]
    fn an_ssh_control_master_is_never_proved_orphaned() {
        // ControlPersist forks the master under init and retitles it `ssh: <path> [mux]`.
        let s = "    1      0      1  12345   0:05.50 Sat Nov 15 20:00:01 2025 S /sbin/launchd\n\
                 \x20 500      1    500   2048   0:01.00 Sat Nov 15 18:00:01 2025 Ss ssh: /tmp/cm/a1b2c3 [mux]\n\
                 \x20 501      1    501   2048   0:01.00 Sat Nov 15 18:00:01 2025 S /usr/bin/ssh host true\n\
                 \x20 502    500    500   1024   0:00.10 Sat Nov 15 18:00:02 2025 S /bin/sleep 9\n";
        let procs = Procs(parse_ps(s));
        let mut proved: HashMap<u32, String> = [
            (500, "dead".into()),
            (501, "dead".into()),
            (502, "dead".into()),
        ]
        .into();
        spare_detached(&procs, &mut proved);
        let mut left: Vec<u32> = proved.into_keys().collect();
        left.sort_unstable();
        assert_eq!(
            left,
            [501],
            "the [mux] master and its ProxyCommand are spared"
        );
        // A master started by hand keeps its argv: -M (alone or in a flag cluster) or a
        // ControlMaster option other than `no`.
        for master in [
            "/usr/bin/ssh -M -S /tmp/cm/x host",
            "ssh -fNM -S /tmp/cm/x host",
            "ssh -MM host",
            "ssh -o ControlMaster=auto host",
            "ssh -oControlMaster=yes host",
        ] {
            assert!(ssh_master(Some(master)), "{master}");
        }
        for not in [
            "ssh -o ControlMaster=no host",
            "ssh -i /k/Mine host",
            "/usr/bin/ssh -fN host",
            "vim notes [mux]",
            "vim -M notes",
        ] {
            assert!(!ssh_master(Some(not)), "{not}");
        }
        assert!(!ssh_master(None));
        assert!(fleet_pids(&procs).contains(&500));
    }

    #[test]
    fn an_agent_program_is_never_a_leftover() {
        // Every `kill::agents` program is in the fleet floor: a retiring agent's leftovers
        // never include one, and a loose `omp` reads as an unmanaged agent, not a leftover.
        for program in crate::kill::agents() {
            let s = format!(
                "    1      0      1  12345   0:05.50 Sat Nov 15 20:00:01 2025 S /sbin/launchd\n\
                 \x20   9      1      9   1024   1:00.00 Sat Nov 15 20:01:00 2025 S /usr/bin/{program}"
            );
            let t = Procs(parse_ps(&s));
            assert!(fleet_pids(&t).contains(&9), "{program}");
        }
    }

    #[test]
    fn argvs_of_answers_for_this_process_beside_a_gone_one() {
        let me = std::process::id();
        let program = std::env::args().next().unwrap();
        // The real case of a gone pid: a child that ended between the two reads. macOS `ps`
        // refuses the whole list for a pid above its largest.
        let mut child = std::process::Command::new("true").spawn().unwrap();
        let gone = child.id();
        child.wait().unwrap();
        for got in [argvs_of(&[me, gone]), ps_argvs(&[me, gone])] {
            let argv = &got.iter().find(|(p, _)| *p == me).expect("own pid").1;
            assert_eq!(argv.first(), Some(&program), "{got:?}");
            assert!(got.iter().all(|(p, a)| *p == me || a.is_empty()), "{got:?}");
        }
    }

    #[test]
    fn one_ps_answers_the_argv_of_many_pids() {
        assert_eq!(
            parse_argvs("    9 /h/node /h/index.js\n10 node\n"),
            [
                (9, vec!["/h/node".into(), "/h/index.js".into()]),
                (10, vec!["node".into()])
            ]
        );
    }

    #[test]
    fn a_macos_ps_line_of_cursors_node_is_named_cursor_agent() {
        let js = "/h/.local/share/cursor-agent/versions/1/index.js";
        let t = parse_ps(&format!(
            "  9 1 9 1024 1:00.00 Sat Nov 15 20:01:00 2025 S /h/.local/bin/agent {js}\n\
             10 9 9 1024 1:00.00 Sat Nov 15 20:01:00 2025 S /h/node {js} worker-server\n"
        ));
        assert_eq!(t[&9].name, "cursor-agent");
        assert_eq!(t[&10].name, "node");
    }

    #[test]
    fn ps_output_parses_every_time_shape() {
        let s = "    1      0      1  12345   0:05.50 Sat Nov 15 20:00:01 2025 S /sbin/launchd\n\
                 \x20  42      1      1  20480  12:34:56 Sat Nov 15 08:00:01 2025 S /opt/bin/herdr\n\
                 \x20  99     42     42   4096 2-03:04:05 Sat Nov 15 18:00:01 2025 S /usr/bin/claude\n\
                 \x20 100     42     42    512   7:08.09 Sat Nov 15 19:00:01 2025 S -zsh\n\
                 \x20   7      1      7   1024   1:00.00 Sat Nov 15 19:30:01 2025 S /opt/tool/agent-fleet -p my proj\n\
                 \x20 bad line\n";
        let t = Procs(parse_ps(s));
        assert_eq!(t.0.len(), 5);
        let p = |pid| &t.0[&pid];
        assert_eq!(p(1).cpu_ms, 5_500);
        assert_eq!(p(42).cpu_ms, (12 * 3600 + 34 * 60 + 56) * 1000);
        assert_eq!(p(99).cpu_ms, ((2 * 24 + 3) * 3600 + 4 * 60 + 5) * 1000);
        assert_eq!(p(100).cpu_ms, (7 * 60 + 8) * 1000 + 90);
        assert_eq!(
            (p(42).ppid, p(42).rss_kb, p(42).name.as_str()),
            (1, 20480, "herdr")
        );
        assert_eq!(p(99).name, "claude", "a path yields its basename");
        assert_eq!(p(7).name, "agent-fleet");
        assert_eq!(
            p(7).args.as_deref(),
            Some("/opt/tool/agent-fleet -p my proj")
        );
        assert!(p(7).started.is_some(), "lstart folds to a start time");
        assert_eq!(p(99).pgid, Some(42));
        assert_eq!(p(100).name, "zsh", "a login shell drops its dash");
        assert!(p(1).cwd.is_none() && !p(1).deleted);
        assert!(t.under(99, "herdr"), "the ancestor walk works off it");
    }

    #[test]
    fn a_parent_cycle_ends_the_tree_walk() {
        let p = procs(&[
            (1, 3, 1, "a"),
            (2, 1, 1, "b"),
            (3, 2, 1, "c"),
            (4, 3, 1, "d"),
        ]);
        let mut t = p.tree(1);
        t.sort();
        assert_eq!(t, vec![1, 2, 3, 4]);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn this_process_has_a_tree() {
        let procs = Procs::read();
        let me = procs.tree(std::process::id());
        assert!(!me.is_empty());
        assert!(procs.sum(&me).0 > 0);
        assert!(procs.tree(u32::MAX).is_empty());
    }

    pub(super) fn proc(ppid: u32, cpu_ms: u64, cwd: &str, deleted: bool) -> Proc {
        Proc {
            start: None,
            ppid,
            cpu_ms,
            rss_kb: 10,
            name: "p".into(),
            cwd: Some(cwd.into()),
            deleted,
            args: None,
            started: None,
            pgid: None,
            sid: None,
            zombie: false,
            service: None,
        }
    }

    /// `kill` binds TERM and KILL to the attempt its first table read: a reused pid, a
    /// zombie, an unreadable start or no pinned start at all is never signalled.
    #[test]
    fn a_kill_signals_only_the_pinned_process_attempt() {
        let t0: DateTime<Utc> = "2026-01-01T00:00:00Z".parse().unwrap();
        let with = |started: Option<DateTime<Utc>>, zombie: bool| {
            let mut p = proc(1, 0, "/w", false);
            p.started = started;
            p.zombie = zombie;
            Procs(HashMap::from([(42, p)]))
        };
        assert!(same_attempt(&with(Some(t0), false), 42, Some(t0)));
        let later = t0 + chrono::Duration::seconds(1);
        assert!(
            !same_attempt(&with(Some(later), false), 42, Some(t0)),
            "reused pid"
        );
        let earlier = t0 - chrono::Duration::seconds(1);
        assert!(
            !same_attempt(&with(Some(earlier), false), 42, Some(t0)),
            "another start"
        );
        assert!(!same_attempt(&with(Some(t0), true), 42, Some(t0)), "zombie");
        assert!(
            !same_attempt(&with(None, false), 42, Some(t0)),
            "unreadable start"
        );
        assert!(
            !same_attempt(&with(Some(t0), false), 42, None),
            "nothing pinned"
        );
        assert!(!same_attempt(&with(Some(t0), false), 43, Some(t0)), "gone");
    }

    #[test]
    fn processes_group_by_worktree_and_orphans_are_flagged() {
        let procs = Procs(HashMap::from([
            (1, proc(0, 0, "/w/a/src", false)),      // the agent
            (2, proc(1, 0, "/w/a", false)),          // under the agent: not a service
            (3, proc(0, 0, "/w/a/web", false)),      // a dev server in a
            (4, proc(0, 0, "/r/main/sub", false)),   // in the main checkout
            (5, proc(0, 0, "/w/gone/x", true)),      // its worktree was deleted
            (7, proc(0, 0, "/w/app/old/y", true)),   // deleted, beside /w/app/live
            (6, proc(0, 0, "/tmp/elsewhere", true)), // deleted, but nowhere near a worktree
        ]));
        let exclude: HashSet<u32> = procs.tree(1).into_iter().collect();
        let wts = vec![
            ("/r/main".to_string(), false),
            ("/w/a".to_string(), true),
            ("/w/app/live".to_string(), true),
        ];
        let g = by_worktree(&procs, &exclude, &wts, |_| Some(false));
        assert_eq!(
            g["/w/a"],
            Group {
                pids: vec![3],
                orphaned: false
            }
        );
        assert_eq!(g["/r/main"].pids, vec![4]);
        assert_eq!(
            g["/w/gone"],
            Group {
                pids: vec![5],
                orphaned: true
            }
        );
        assert_eq!(g["/w/app/old"].pids, vec![7], "the deepest home names it");
        assert_eq!(g.len(), 4, "{g:?}");
    }

    #[test]
    fn an_unreadable_worktree_root_is_not_proof_it_is_gone() {
        let procs = Procs(HashMap::from([(5, proc(0, 0, "/w/gone/x", true))]));
        let wts = vec![("/w/a".to_string(), true)]; // makes /w a worktree home
        let g = by_worktree(&procs, &HashSet::new(), &wts, |_| None);
        assert!(
            !g.contains_key("/w/gone"),
            "a stat error is unknown, never evidence the worktree is gone"
        );
    }

    #[test]
    fn a_deleted_subdirectory_of_a_live_checkout_is_not_an_orphan() {
        let mut herdr = proc(0, 0, "/r", false);
        herdr.name = "herdr".into();
        let procs = Procs(HashMap::from([
            (1, herdr),
            (2, proc(1, 0, "/home/p/app", false)), // a pane shell in the main checkout
            (3, proc(0, 0, "/home/p/app", false)), // a server there
            (4, proc(0, 0, "/home/p/app/design/tmp", true)), // its subdirectory was deleted
            (5, proc(0, 0, "/home/p/gone-wt", true)), // a worktree beside it, deleted
            (6, proc(0, 0, "/home/p/still-here/x", true)), // deleted inside a dir that exists
        ]));
        let wts = vec![
            ("/home/p/app".to_string(), false),
            ("/home/p/app-wt".to_string(), true), // makes /home/p a worktree home
        ];
        let g = by_worktree(&procs, &HashSet::new(), &wts, |d| {
            Some(d == "/home/p/still-here")
        });
        assert_eq!(
            g["/home/p/app"],
            Group {
                pids: vec![3, 4],
                orphaned: false
            }
        );
        assert_eq!(
            g["/home/p/gone-wt"],
            Group {
                pids: vec![5],
                orphaned: true
            }
        );
        assert_eq!(
            g.len(),
            2,
            "no pane shell, no herdr, nothing under an existing dir: {g:?}"
        );
    }

    #[test]
    fn cpu_counts_new_processes_whole() {
        let before = Procs(HashMap::from([(1, proc(0, 1000, "/", false))]));
        let after = Procs(HashMap::from([
            (1, proc(0, 1500, "/", false)),
            (2, proc(1, 300, "/", false)),
        ]));
        assert_eq!(after.cpu_pct(&before, &[1, 2], 1000), 80);
    }

    #[test]
    fn a_programs_own_daemon_is_infrastructure_not_a_session() {
        let argv = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert!(is_infra(&argv(&["/x/bin/codex", "app-server", "daemon"])));
        assert!(is_infra(&argv(&["/x/bin/claude", "daemon"])));
        assert!(!is_infra(&argv(&["/x/bin/codex"])));
        assert!(!is_infra(&argv(&[
            "/x/bin/claude",
            "--dangerously-skip-permissions"
        ])));
        // a "daemon" inside a -p prompt is no daemon — ps splits the quoted argument
        assert!(!is_infra(&argv(&[
            "/x/bin/claude",
            "-p",
            "restart",
            "the",
            "daemon"
        ])));
        assert!(!is_infra(&argv(&["/x/bin/claude", "-p", "daemon"])));
    }

    #[test]
    fn a_daemons_children_are_infrastructure_too() {
        let t = procs(&[(1, 0, 1, "codex"), (2, 1, 1, "codex"), (3, 2, 2, "codex")]);
        let infra: HashSet<u32> = [1].into_iter().collect();
        assert!(t.under_any(3, &infra));
        assert!(!t.under_any(3, &HashSet::new()));
    }

    #[test]
    fn occupants_splits_an_agents_leftovers_from_foreign_occupants() {
        let at = |ppid: u32, name: &str| {
            let mut p = proc(ppid, 0, "/w/dv-9/srv", false);
            p.name = name.into();
            p
        };
        let t = Procs(HashMap::from([
            (10, at(1, "node")),        // a reparented dev server: the agent's own
            (11, at(10, "npm")),        // under the agent's own: own too
            (12, at(1, "claude")),      // an agent program is never a leftover
            (13, at(12, "bash")),       // and nothing under one is either
            (14, at(1, "agent-fleet")), // the fleet's own: foreign
            (15, at(1, "node")),        // the caller's own pid: foreign
            (16, {
                let mut p = at(1, "vi");
                p.zombie = true;
                p
            }), // already dead: neither
            (17, proc(1, 0, "/w/other/x", false)), // outside the worktree: ignored
            // A live non-fleet parent (an sshd, a tmux server) is rooted elsewhere: what it
            // holds in the tree is never proved the agent's own and stays a refusal.
            (18, proc(1, 0, "/", false)),
            (19, at(18, "bash")),
            (20, proc(1, 0, "/w/other", false)),
            (21, at(20, "zsh")),
            // A tmux server launched in the tree daemonizes and keeps the tree as cwd — the
            // reparented shape of a leftover — but it is never proved, and the pane it holds
            // in the tree is never swept either. Its comm is "tmux: server", not "tmux".
            (22, at(1, "tmux: server")),
            (23, at(22, "bash")),
            // A screen daemon reports itself as SCREEN.
            (24, at(1, "SCREEN")),
            (25, at(24, "sh")),
            // An ssh ControlMaster a `git push` in the tree backgrounded keeps the tree as cwd;
            // it and its ProxyCommand serve other sessions: never a leftover.
            (26, {
                let mut p = at(1, "ssh");
                p.args = Some("ssh: /tmp/cm/a1b2c3 [mux]".into());
                p
            }),
            (27, at(26, "nc")),
        ]));
        let me: HashSet<u32> = [15].into_iter().collect();
        let (own, foreign) = occupants(&t, "/w/dv-9", &me);
        assert_eq!(own.iter().map(|l| l.pid).collect::<Vec<_>>(), vec![10, 11]);
        assert_eq!(
            foreign,
            vec![
                "SCREEN",
                "agent-fleet",
                "bash",
                "claude",
                "nc",
                "node",
                "sh",
                "ssh",
                "tmux: server",
                "zsh"
            ]
        );
    }

    #[test]
    fn a_proof_holds_only_for_a_process_still_in_a_live_orphan_tree() {
        // 20 hangs off init; 21 runs under it; 30 is a person's program under a pane shell
        // that sits under a (reparented) herdr server, which is no proof root.
        let t = Procs(HashMap::from([
            (20, proc(1, 0, "/w", false)),
            (21, proc(20, 0, "/w", false)),
            (10, proc(1, 0, "/w", false)),
            (11, proc(10, 0, "/w", false)),
            (30, proc(11, 0, "/w", false)),
        ]));
        let roots = HashSet::from([20, 21, 30]);
        assert!(in_live_orphan_tree(&t, &roots, 20), "itself reparented");
        assert!(in_live_orphan_tree(&t, &roots, 21), "under a proof root");
        assert!(
            !in_live_orphan_tree(&t, &roots, 30),
            "attached to a live parent, its reparented ancestor proves nothing"
        );
    }

    #[test]
    fn worktree_orphans_proves_only_a_reparented_process_in_a_dead_worktree() {
        let now = Utc::now();
        let at = |ppid: u32, pgid: u32, cwd: &str| {
            let mut p = proc(ppid, 0, cwd, false);
            p.name = "node".into();
            p.pgid = Some(pgid);
            p.started = Some(now - chrono::Duration::hours(1));
            p
        };
        let t = Procs(HashMap::from([
            // a parent still around, its own group leader
            (5, proc(1, 0, "/w/live", false)),
            // reparented to init, cwd in a retired worktree, old: proved
            (20, at(1, 20, "/wt/ret/x")),
            // reparented, cwd deleted under a gone worktree, idle: proved
            (21, {
                let mut p = at(1, 21, "/wt/gone/x");
                p.deleted = true;
                p
            }),
            // parent alive and its own group leader: not reparented, same cwd as 20
            (22, at(5, 5, "/wt/ret/x")),
            // reparented in a retired worktree, but new and busy: not proved
            (23, {
                let mut p = at(1, 23, "/wt/ret/x");
                p.started = Some(now);
                p.cpu_ms = 9;
                p
            }),
            // an agent program rooted there is never proved
            (24, {
                let mut p = at(1, 24, "/wt/ret/x");
                p.name = "claude".into();
                p
            }),
            // neither is a session mux's server, whatever tree it daemonized in
            (30, {
                let mut p = at(1, 30, "/wt/ret/x");
                p.name = "tmux".into();
                p
            }),
            // the sweep's own pids are never proved
            (25, at(1, 25, "/wt/ret/x")),
            // a live agent's worktree is nobody's graveyard
            (26, at(1, 26, "/w/live/x")),
            // reparented under a live tree nested inside a grave path: not proved
            (29, at(1, 29, "/wt/ret/live/x")),
            // its group leader died and its parent is gone from the table: reparented
            // without ppid 1, proved under a gone root
            (27, at(66, 99, "/wt/gone/y")),
            // `by_worktree` already grouped it under the deleted root: cwd needn't match
            (28, at(1, 28, "/far/away")),
            (6, {
                let mut p = proc(1, 0, "/w/live", false);
                p.name = "bash".into();
                p.pgid = Some(6);
                p
            }),
        ]));
        let mut before = Procs::default();
        for (&pid, p) in &t.0 {
            before.0.insert(pid, p.clone());
        }
        before.0.get_mut(&23).unwrap().cpu_ms = 0; // 23 burned 9 ms between samples
        let retired = vec!["/wt/ret".to_string()];
        let gone = vec!["/wt/gone".to_string()];
        let in_deleted: HashSet<u32> = [28].into_iter().collect();
        let exclude: HashSet<u32> = [25].into_iter().collect();
        let live = vec!["/w/live".to_string(), "/wt/ret/live".to_string()];
        let graves = Graves {
            retired: &retired,
            gone: &gone,
            in_deleted: &in_deleted,
            live: &live,
        };
        let found = worktree_orphans(&t, &before, &graves, &exclude, now, ORPHAN_MIN);
        assert_eq!(
            found,
            HashMap::from([
                (20, "worktree retired"),
                (21, "worktree gone"),
                (27, "worktree gone"),
                (28, "worktree gone"),
            ])
        );
    }

    #[test]
    fn idle_evidence_dies_with_the_process_attempt_it_measured() {
        let now = Utc::now();
        let young = now - chrono::Duration::seconds(2);
        let previous = now - chrono::Duration::seconds(30);
        let fixture = |cwd: &str| {
            let mut p = proc(1, 0, cwd, false);
            p.pgid = Some(40);
            p.started = Some(young);
            p
        };
        let stale_before = |p: &Proc| {
            let mut b = p.clone();
            b.started = Some(previous);
            Procs(HashMap::from([(40, b)]))
        };

        let p = fixture("/wt/gone/x");
        let t = Procs(HashMap::from([(40, p.clone())]));
        let retired = Vec::new();
        let gone = vec!["/wt/gone".to_string()];
        let in_deleted = HashSet::new();
        let live = Vec::new();
        let graves = Graves {
            retired: &retired,
            gone: &gone,
            in_deleted: &in_deleted,
            live: &live,
        };
        assert!(
            worktree_orphans(
                &t,
                &stale_before(&p),
                &graves,
                &HashSet::new(),
                now,
                ORPHAN_MIN
            )
            .is_empty(),
            "the earlier sample named another process attempt"
        );
        let same = Procs(HashMap::from([(40, p.clone())]));
        assert_eq!(
            worktree_orphans(&t, &same, &graves, &HashSet::new(), now, ORPHAN_MIN),
            HashMap::from([(40, "worktree gone")]),
            "the same attempt's unchanged cpu is idle evidence"
        );

        let p = fixture("/w/live/x");
        let t = Procs(HashMap::from([(40, p.clone())]));
        let trees = vec!["/w/live".to_string()];
        assert!(
            live_strays(
                &t,
                &stale_before(&p),
                &trees,
                &HashSet::new(),
                now,
                ORPHAN_MIN
            )
            .is_empty(),
            "a live-tree stray likewise needs the same attempt's idle evidence"
        );
        let same = Procs(HashMap::from([(40, p.clone())]));
        assert_eq!(
            live_strays(&t, &same, &trees, &HashSet::new(), now, ORPHAN_MIN),
            HashMap::from([(40, LIVE_WHY)])
        );
    }

    #[test]
    fn idle_evidence_needs_a_known_process_start() {
        let now = Utc::now();
        let mut p = proc(1, 0, "/wt/gone/x", false);
        p.pgid = Some(40);
        p.started = None;
        let t = Procs(HashMap::from([(40, p.clone())]));
        let before = Procs(HashMap::from([(40, p)]));
        let retired = Vec::new();
        let gone = vec!["/wt/gone".to_string()];
        let in_deleted = HashSet::new();
        let live = Vec::new();
        let graves = Graves {
            retired: &retired,
            gone: &gone,
            in_deleted: &in_deleted,
            live: &live,
        };
        assert!(
            worktree_orphans(&t, &before, &graves, &HashSet::new(), now, ORPHAN_MIN).is_empty(),
            "two unknown starts are no proof of one process attempt"
        );
    }

    #[test]
    fn unheld_strays_proves_a_reparented_stray_in_an_unheld_worktree() {
        let now = Utc::now();
        let at = |ppid: u32, pgid: u32, cwd: &str| {
            let mut p = proc(ppid, 0, cwd, false);
            p.name = "node".into();
            p.pgid = Some(pgid);
            p.started = Some(now - chrono::Duration::hours(1));
            p
        };
        let t = Procs(HashMap::from([
            // reparented into a worktree no live agent holds, old: proved
            (40, at(1, 40, "/wt/free/x")),
            // reparented into it but young and busy: not proved
            (41, {
                let mut p = at(1, 41, "/wt/free/x");
                p.started = Some(now);
                p.cpu_ms = 9;
                p
            }),
            // a fleet process is never proved
            (42, {
                let mut p = at(1, 42, "/wt/free/x");
                p.name = "agent-fleet".into();
                p
            }),
            // nor is a process under one
            (43, {
                let mut p = at(42, 43, "/wt/free/x");
                p.pgid = Some(43);
                p
            }),
            // the caller's own pids are never proved
            (44, at(1, 44, "/wt/free/x")),
            // outside the unheld tree: no proof here
            (45, at(1, 45, "/wt/other/x")),
        ]));
        let mut before = Procs::default();
        for (&pid, p) in &t.0 {
            before.0.insert(pid, p.clone());
        }
        before.0.get_mut(&41).unwrap().cpu_ms = 0;
        let trees = vec!["/wt/free".to_string()];
        let exclude: HashSet<u32> = [44].into_iter().collect();
        let found = unheld_strays(&t, &before, &trees, &exclude, now);
        assert_eq!(found, HashMap::from([(40, UNHELD_WHY)]));
    }

    /// #2957: `setup` tells a person that a program in a terminal window that stays open is
    /// kept, and one left in the background is not.
    #[test]
    fn a_server_in_an_open_terminal_is_kept_and_one_left_in_the_background_is_not() {
        let now = Utc::now();
        let at = |name: &str, ppid: u32, cwd: &str| {
            let mut p = proc(ppid, 0, cwd, false);
            p.name = name.into();
            p.started = Some(now - chrono::Duration::hours(1));
            p
        };
        let t = Procs(HashMap::from([
            (1, at("systemd", 0, "/")),
            (10, at("terminal", 1, "/home")),
            // Its shell stands in the worktree, and the server runs under it.
            (11, at("zsh", 10, "/wt/free")),
            (12, at("npm", 11, "/wt/free")),
            (13, at("node", 12, "/wt/free")),
            // What started this one has ended.
            (20, at("node", 1, "/wt/free")),
        ]));
        let trees = vec!["/wt/free".to_string()];
        let found = unheld_strays(&t, &t, &trees, &HashSet::new(), now);
        assert_eq!(found, HashMap::from([(20, UNHELD_WHY)]));
    }

    #[test]
    fn an_unheld_busy_stray_waits_unheld_min_not_orphan_min() {
        // #366: a job someone may still be running over ssh, 3 min old: no verdict, busy or
        // idle (a job waiting on a browser or the network looks idle between two samples).
        let now = Utc::now();
        let at = |age: Option<i64>, cpu_ms: u64| {
            let mut p = proc(1, cpu_ms, "/wt/free/x", false);
            p.pgid = Some(40);
            p.started = age.map(|m| now - chrono::Duration::minutes(m));
            p
        };
        let trees = vec!["/wt/free".to_string()];
        let found = |age: Option<i64>, busy: bool| {
            let t = Procs(HashMap::from([(40, at(age, if busy { 9 } else { 0 }))]));
            let before = Procs(HashMap::from([(40, at(age, 0))]));
            unheld_strays(&t, &before, &trees, &HashSet::new(), now)
        };
        assert!(UNHELD_MIN > ORPHAN_MIN);
        for busy in [true, false] {
            assert!(found(Some(3), busy).is_empty(), "3 min old: too young");
            assert_eq!(found(Some(11), busy), HashMap::from([(40, UNHELD_WHY)]));
            assert!(found(None, busy).is_empty(), "no start time: never proved");
        }
    }

    #[test]
    fn live_strays_flags_a_reparented_stray_in_a_live_worktree_but_kills_nothing() {
        let now = Utc::now();
        let at = |ppid: u32, pgid: u32, cwd: &str| {
            let mut p = proc(ppid, 0, cwd, false);
            p.name = "node".into();
            p.pgid = Some(pgid);
            p.started = Some(now - chrono::Duration::hours(1));
            p
        };
        let t = Procs(HashMap::from([
            // a live parent, its own group leader
            (5, {
                let mut p = proc(0, 0, "/w/live", false);
                p.pgid = Some(5);
                p
            }),
            // reparented into the live tree, old: the flag
            (30, at(1, 30, "/w/live/x")),
            // reparented into it but young and busy: not proved
            (31, {
                let mut p = at(1, 31, "/w/live/x");
                p.started = Some(now);
                p.cpu_ms = 9;
                p
            }),
            // a live parent in the tree: the stray's own shell still owns it
            (32, at(5, 5, "/w/live/x")),
            // reparented in a dead worktree: `worktree_orphans`'s ground, not this one's
            (33, at(1, 33, "/wt/dead/x")),
            // a fleet process is never flagged
            (34, {
                let mut p = at(1, 34, "/w/live/x");
                p.name = "agent-fleet".into();
                p
            }),
            // the caller's own pids are never flagged
            (35, at(1, 35, "/w/live/x")),
        ]));
        let mut before = Procs::default();
        for (&pid, p) in &t.0 {
            before.0.insert(pid, p.clone());
        }
        before.0.get_mut(&31).unwrap().cpu_ms = 0;
        let trees = vec!["/w/live".to_string()];
        let exclude: HashSet<u32> = [35].into_iter().collect();
        let found = live_strays(&t, &before, &trees, &exclude, now, ORPHAN_MIN);
        assert_eq!(found, HashMap::from([(30, LIVE_WHY)]));
    }

    pub(super) fn reparented(pid: u32, now: DateTime<Utc>) -> Proc {
        let mut p = proc(1, 0, "/tmp/x", false);
        p.name = "node".into();
        p.pgid = Some(pid);
        p.started = Some(now - chrono::Duration::hours(1));
        p
    }

    #[test]
    fn a_service_units_cgroup_leaf_is_kept_and_a_scope_is_not() {
        // A systemd --user unit under the manager's app.slice, and a system unit.
        assert_eq!(
            service_unit("0::/user.slice/user-1000.slice/user@1000.service/app.slice/x.service"),
            Some("x.service".to_string())
        );
        assert_eq!(
            service_unit("0::/system.slice/sshd.service"),
            Some("sshd.service".to_string())
        );
        // A login session, and a tmux/herdr pane: scopes, never a service.
        assert_eq!(
            service_unit("0::/user.slice/user-1000.slice/session-3.scope"),
            None
        );
        assert_eq!(
            service_unit(
                "0::/user.slice/user-1000.slice/user@1000.service/session.slice/herdr-fleet.scope"
            ),
            None
        );
        assert_eq!(
            service_unit(
                "0::/user.slice/user-1000.slice/user@1000.service/app.slice/run-u42.scope"
            ),
            None
        );
        // A slice leaf, init.scope and the root are no service either.
        assert_eq!(service_unit("0::/user.slice/user-1000.slice"), None);
        assert_eq!(service_unit("0::/init.scope"), None);
        assert_eq!(service_unit("0::/"), None);
        // cgroup v1: the `name=systemd` hierarchy carries the unit; the others don't.
        assert_eq!(
            service_unit(
                "11:pids:/user.slice\n2:cpu:/\n1:name=systemd:/user.slice/user-1000.slice/user@1000.service/app.slice/x.service"
            ),
            Some("x.service".to_string())
        );
        assert_eq!(service_unit("11:pids:/user.slice/session-3.scope"), None);
    }

    /// #3083: whether one is launchd's own asks for all of them, apps and the fleet's too.
    #[test]
    fn every_pid_launchd_names_is_read_and_a_text_without_its_jobs_is_none() {
        use crate::platform::tools::{launchd_domain_pids, launchd_pids};
        let list = "PID\tStatus\tLabel\n123\t0\tcom.example.srv\n-\t0\tcom.example.off\n\
                    300\t0\tapplication.com.example.gui\n400\t0\tagent-fleet.host\n";
        assert_eq!(launchd_pids(list), HashSet::from([123, 300, 400]));
        let domain = "gui/501 = {\n\ttype = login\n\tservices = {\n\
                      \t\t       0      - \tcom.example.off\n\
                      \t\t     412      0 \tcom.example.srv\n\t}\n\n\
                      \tendpoints = {\n\t\t 99 x\n\t}\n}\n";
        assert_eq!(launchd_domain_pids(domain), Some(HashSet::from([412])));
        assert_eq!(launchd_domain_pids("Could not find domain\n"), None);
        assert_eq!(
            launchd_domain_pids("gui/501 = {\n\tservices = {\n\t\t 4"),
            None
        );
    }

    #[test]
    fn a_launchd_jobs_list_row_names_its_pid() {
        let list = "PID\tStatus\tLabel\n\
                    123\t0\tcom.example.srv\n\
                    -\t0\tcom.example.off\n\
                    200\t-7\tcom.example.other\n\
                    300\t0\tapplication.com.example.gui\n\
                    400\t0\tagent-fleet.host\n";
        let u = launchd_units(list);
        assert_eq!(u[&123], "com.example.srv");
        assert_eq!(u[&200], "com.example.other");
        assert_eq!(
            u.len(),
            2,
            "no row for the header, a job not running, a GUI app or the fleet's own jobs"
        );
    }

    #[test]
    fn the_scanners_own_unit_never_marks_a_process_service_owned() {
        // Whatever unit `agent-fleet` itself runs in — the host's service — never
        // exempts: a ready-script leftover reparented into it must stay provable.
        let own = Some("agent-fleet.service");
        assert_eq!(
            unless_own(service_unit("0::/system.slice/x.service"), own),
            Some("x.service".to_string())
        );
        assert_eq!(
            unless_own(service_unit("0::/system.slice/agent-fleet.service"), own),
            None
        );
    }

    #[test]
    fn spare_services_spares_only_proved_service_pids() {
        let srv = |ppid: u32, unit: Option<&str>| {
            let mut p = proc(ppid, 0, "/w/dv-9", false);
            p.service = unit.map(str::to_string);
            p
        };
        // 10: a proved service unit's process; 11: a proved pid whose own leaf is a
        // scope under that service — no service ownership; 12: an ordinary orphan;
        // 13: a service pid nothing proved.
        let t = Procs(HashMap::from([
            (10, srv(1, Some("x.service"))),
            (11, srv(10, None)),
            (12, srv(1, None)),
            (13, srv(1, Some("y.service"))),
        ]));
        let mut proved = HashMap::from([
            (10, "worktree retired".to_string()),
            (11, "worktree retired".to_string()),
            (12, "worktree retired".to_string()),
        ]);
        let serviced = spare_services(&t, &mut proved);
        assert_eq!(
            serviced,
            HashMap::from([(10, "x.service".to_string())]),
            "only what it spared is reported"
        );
        let mut left: Vec<u32> = proved.keys().copied().collect();
        left.sort_unstable();
        assert_eq!(
            left,
            [11, 12],
            "a scope-leaf child of a .service stays provable"
        );
    }

    #[test]
    fn a_service_process_is_not_its_worktrees_process() {
        let mut srv = proc(0, 0, "/w/gone/x", true);
        srv.service = Some("files.service".into());
        let procs = Procs(HashMap::from([
            (5, proc(0, 0, "/w/gone/y", true)),
            (6, srv),
        ]));
        let wts = vec![("/w/a".to_string(), true)]; // makes /w a worktree home
        let g = by_worktree(&procs, &HashSet::new(), &wts, |_| Some(false));
        assert_eq!(
            g["/w/gone"].pids,
            vec![5],
            "the service manager's own is out"
        );
        assert!(g["/w/gone"].orphaned);
    }

    #[test]
    fn a_service_process_in_a_retiring_tree_is_foreign() {
        let at = |ppid: u32, name: &str, unit: Option<&str>| {
            let mut p = proc(ppid, 0, "/w/dv-9/srv", false);
            p.name = name.into();
            p.service = unit.map(str::to_string);
            p
        };
        let t = Procs(HashMap::from([
            (10, at(1, "node", Some("srv.service"))),
            (11, at(10, "sh", Some("srv.service"))),
        ]));
        let (own, foreign) = occupants(&t, "/w/dv-9", &HashSet::new());
        assert!(
            own.is_empty(),
            "a service manager's own is never a leftover"
        );
        assert_eq!(foreign, vec!["node", "sh"]);
    }

    #[test]
    fn bytes_names_each_unit() {
        assert_eq!(bytes(120), "120 B");
        assert_eq!(bytes(8_400), "8.4 KB");
        assert_eq!(bytes(412_000_000), "412.0 MB");
        assert_eq!(bytes(3_650_000_000), "3.6 GB");
    }

    /// A `ps` table as `Procs::read` has it on macOS.
    fn parse_ps(s: &str) -> HashMap<u32, Proc> {
        named(crate::platform::tools::parse_ps(s))
    }

    #[test]
    fn only_the_empty_leftovers_of_ended_processes_are_removed() {
        use std::os::unix::fs::PermissionsExt;
        let t = tempfile::tempdir().unwrap();
        let mut child = std::process::Command::new("true").spawn().unwrap();
        let ended = child.id();
        child.wait().unwrap();
        let live = std::process::id();
        let path = |name: String| t.path().join(name);
        // A locked folder left behind would keep the temp folder for good, also after a failed
        // assertion (#2288).
        struct Unlock(std::path::PathBuf);
        impl Drop for Unlock {
            fn drop(&mut self) {
                let owner = std::fs::Permissions::from_mode(0o700);
                let _ = std::fs::set_permissions(&self.0, owner);
            }
        }
        let _unlock = Unlock(path(format!("sandbox-blocked-dir.{live}")));
        for pid in [ended, live] {
            std::fs::write(path(format!("sandbox-blocked.{pid}")), "").unwrap();
            let dir = path(format!("sandbox-blocked-dir.{pid}"));
            std::fs::create_dir(&dir).unwrap();
            std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o0)).unwrap();
        }
        let written = path(format!("sandbox-blocked.0{ended}"));
        std::fs::write(&written, "x").unwrap();
        let other = path(format!("config.{ended}"));
        std::fs::write(&other, "").unwrap();
        remove_sandbox_leftovers(t.path());
        assert!(!path(format!("sandbox-blocked.{ended}")).exists());
        assert!(!path(format!("sandbox-blocked-dir.{ended}")).exists());
        assert!(path(format!("sandbox-blocked.{live}")).exists());
        assert!(path(format!("sandbox-blocked-dir.{live}")).exists());
        assert!(written.exists() && other.exists());
    }
}
