//! Linux: `/proc`, systemd and the XDG folders.

use std::collections::{HashMap, HashSet};
use std::ffi::{CStr, OsStr};
use std::net::SocketAddr;
use std::os::fd::{AsRawFd as _, BorrowedFd};
use std::os::unix::fs::PermissionsExt as _;
use std::os::unix::process::CommandExt as _;
use std::path::{Path, PathBuf};
use std::process::Command;

use chrono::{DateTime, Utc};

use super::procfs::{
    parse_btime, parse_glance, parse_meminfo, parse_mounts, parse_stat, parse_tpgid, service_unit,
    socket_user, stat_zombie, unless_own,
};
use super::{BootStart, Facts, Glance, Memory, Power, Proc, Services};

pub(super) const FACTS: Facts = Facts {
    expr: "/usr/bin/expr",
    opener: "xdg-open",
    caches: ".cache",
    tool_caches: &[],
    socket_path_max: 107,
    tmp: &["/tmp"],
    tmpdir_is_apps: false,
    apple_devices: false,
    service_stops_all: true,
    unpacked_debuginfo: false,
    published_only: false,
    download: if cfg!(target_arch = "x86_64") {
        Some("agent-fleet-x86_64-unknown-linux-gnu")
    } else {
        None
    },
    maxrss_unit: 1024,
    oom_score: Some("/proc/$$/oom_score_adj"),
    lower_shell: Some("{ renice -n 10 -p $$; ionice -c 2 -n 7 -p $$; } >/dev/null 2>&1; true"),
    lower_replaces_shell: false,
    lower_check: "[ \"$(nice)\" -ge 10 ] && echo low",
};

/// macOS only: Linux asks `nice`.
pub fn base_priority(_: u32) -> Option<i32> {
    None
}

/// Nice 10 and the last best-effort disk priority (not idle, which a busy disk starves), both
/// inherited. A process already further down stays there.
pub fn lower_command(program: &OsStr) -> Command {
    const NICE: libc::c_int = 10;
    const WHO_PROCESS: libc::c_long = 1;
    const CLASS_SHIFT: libc::c_long = 13;
    const BEST_EFFORT: libc::c_long = 2;
    const IDLE: libc::c_long = 3;
    let mut c = Command::new(program);
    // SAFETY: these calls only change the child's own priority, and are safe after a fork.
    unsafe {
        c.pre_exec(|| {
            if libc::getpriority(libc::PRIO_PROCESS, 0) < NICE {
                libc::setpriority(libc::PRIO_PROCESS, 0, NICE);
            }
            let io = libc::syscall(libc::SYS_ioprio_get, WHO_PROCESS, 0 as libc::c_long);
            if io < 0 || io >> CLASS_SHIFT != IDLE {
                libc::syscall(
                    libc::SYS_ioprio_set,
                    WHO_PROCESS,
                    0 as libc::c_long,
                    (BEST_EFFORT << CLASS_SHIFT) | 7,
                );
            }
            Ok(())
        });
    }
    c
}

fn text(path: &str) -> Option<String> {
    std::fs::read_to_string(path).ok()
}

pub(crate) fn peer_user(peer: SocketAddr, local: SocketAddr) -> Option<u32> {
    // A read of a table may miss a row while others change: it is looked at more than once.
    (0..3).find_map(|_| {
        ["/proc/net/tcp", "/proc/net/tcp6"]
            .iter()
            .find_map(|table| socket_user(&text(table)?, peer, local))
    })
}

fn of(pid: u32, file: &str) -> Option<String> {
    text(&format!("/proc/{pid}/{file}"))
}

fn clock_tick() -> u64 {
    // SAFETY: sysconf only reads configuration.
    unsafe { libc::sysconf(libc::_SC_CLK_TCK) }.max(1) as u64
}

/// The epoch second the machine booted.
fn booted() -> Option<i64> {
    parse_btime(&text("/proc/stat")?)
}

pub fn booted_at() -> Option<DateTime<Utc>> {
    DateTime::from_timestamp(booted()?, 0)
}

fn boot_id() -> Option<String> {
    let id = text("/proc/sys/kernel/random/boot_id")?.trim().to_string();
    (!id.is_empty()).then_some(id)
}

fn pids() -> impl Iterator<Item = u32> {
    let dir = std::fs::read_dir("/proc").into_iter().flatten().flatten();
    dir.filter_map(|e| e.file_name().to_str()?.parse().ok())
}

pub fn processes() -> HashMap<u32, Proc> {
    // SAFETY: sysconf only reads configuration.
    let page = unsafe { libc::sysconf(libc::_SC_PAGESIZE) }.max(1) as u64;
    let (tick, boot, boot_id) = (clock_tick(), booted(), boot_id());
    let own = own_unit();
    let mut all = HashMap::new();
    for pid in pids() {
        let Some(stat) = of(pid, "stat") else {
            continue;
        };
        let Some((ppid, ticks, pages, boot_ticks, pgid, sid)) = parse_stat(&stat) else {
            continue;
        };
        let cwd = cwd(pid);
        let deleted = cwd.as_deref().is_some_and(|c| c.ends_with(" (deleted)"));
        let args = argv(pid).join(" ");
        all.insert(
            pid,
            Proc {
                ppid,
                cpu_ms: ticks * 1000 / tick,
                rss_kb: pages * page / 1024,
                name: of(pid, "comm").unwrap_or_default().trim().to_string(),
                cwd: cwd.map(|c| c.trim_end_matches(" (deleted)").to_string()),
                deleted,
                args: (!args.is_empty()).then_some(args),
                started: boot
                    .and_then(|b| DateTime::from_timestamp(b + (boot_ticks / tick) as i64, 0)),
                start: boot_id.clone().map(|boot_id| BootStart {
                    boot_id,
                    ticks: boot_ticks,
                }),
                pgid: Some(pgid),
                sid: Some(sid),
                zombie: stat_zombie(&stat),
                service: unit_of(pid, own.as_deref()),
            },
        );
    }
    all
}

fn start_ticks(pid: u32) -> Option<u64> {
    parse_stat(&of(pid, "stat")?).map(|(_, _, _, ticks, _, _)| ticks)
}

pub fn terminal_front(pid: u32) -> Option<u32> {
    parse_tpgid(&of(pid, "stat")?)
}

pub fn started(pid: u32) -> Option<DateTime<Utc>> {
    let ticks = start_ticks(pid)?;
    DateTime::from_timestamp(booted()? + (ticks / clock_tick()) as i64, 0)
}

pub fn started_exact(pid: u32) -> Option<DateTime<Utc>> {
    let (ticks, hz) = (start_ticks(pid)?, clock_tick());
    DateTime::from_timestamp(
        booted()? + (ticks / hz) as i64,
        ((ticks % hz) * 1_000_000_000 / hz) as u32,
    )
}

pub fn started_beside_files(pid: u32) -> Option<DateTime<Utc>> {
    // The age since boot, both sides in the kernel's own units, taken from the clock of now.
    let start = start_ticks(pid)? as f64 / clock_tick() as f64;
    let (up, now) = one_moment(uptime, Utc::now)?;
    let age = up - start;
    Some(now - chrono::Duration::milliseconds((age.max(0.0) * 1000.0) as i64))
}

fn uptime() -> Option<f64> {
    let up = text("/proc/uptime")?;
    up.split_whitespace().next()?.parse().ok()
}

/// The time since boot and the wall clock of one moment. A thread put aside between the two
/// would make every start later by the pause, so the wall clock is read on both sides, and
/// all again when they are apart or it went back. `None` when no try is close enough: no
/// answer is doubt, a wrong one frees a lock.
fn one_moment(
    up: impl Fn() -> Option<f64>,
    wall: impl Fn() -> DateTime<Utc>,
) -> Option<(f64, DateTime<Utc>)> {
    const TRIES: usize = 5;
    const APART: chrono::TimeDelta = chrono::TimeDelta::milliseconds(20);
    for _ in 0..TRIES {
        let before = wall();
        let up = up()?;
        let after = wall();
        if (chrono::TimeDelta::zero()..=APART).contains(&(after - before)) {
            return Some((up, after));
        }
    }
    None
}

pub fn memory_pressed() -> bool {
    false
}

pub fn memory_word() -> super::MemoryWord {
    text("/proc/pressure/memory")
        .and_then(|s| super::procfs::parse_waiting(&s))
        .map_or(super::MemoryWord::Silent, super::MemoryWord::Waiting)
}

pub fn memory_held(pid: u32) -> Option<u64> {
    Some(super::procfs::parse_held(&of(pid, "status")?))
}

pub fn program_name(_: u32) -> Option<String> {
    None
}

pub fn full_swap_is_a_shortage() -> bool {
    true
}

pub fn boot_start(pid: u32) -> Option<BootStart> {
    Some(BootStart {
        ticks: start_ticks(pid)?,
        boot_id: boot_id()?,
    })
}

pub fn glance(pid: u32) -> Option<Glance> {
    parse_glance(&of(pid, "stat")?)
}

pub fn argv(pid: u32) -> Vec<String> {
    let line = std::fs::read(format!("/proc/{pid}/cmdline")).unwrap_or_default();
    line.split(|&c| c == 0)
        .filter(|s| !s.is_empty())
        .map(|s| String::from_utf8_lossy(s).into_owned())
        .collect()
}

/// Only a process that hides its own, or another user's.
pub fn hides_environments() -> bool {
    false
}

/// Asked only where environments are hidden.
pub fn has_terminal(_: u32) -> Option<bool> {
    None
}

/// Whether `pid` has a controlling terminal, as `stat` says.
pub fn on_terminal(pid: u32) -> Option<bool> {
    // The name, in brackets, may hold anything: the fields count from its end.
    let stat = of(pid, "stat")?;
    let tty = stat.rsplit_once(')')?.1.split_whitespace().nth(4)?;
    Some(tty != "0")
}

/// Asked only where environments are hidden.
pub fn service_pids() -> Option<std::collections::HashSet<u32>> {
    None
}

pub fn argvs(pids: &[u32]) -> Vec<(u32, Vec<String>)> {
    pids.iter().map(|&p| (p, argv(p))).collect()
}

pub fn cwd(pid: u32) -> Option<String> {
    let cwd = std::fs::read_link(format!("/proc/{pid}/cwd")).ok()?;
    Some(cwd.to_string_lossy().into_owned())
}

/// The terminal on the stdin of `pid`, `None` when it has none or that cannot be told.
pub fn terminal_of(pid: u32) -> Option<std::path::PathBuf> {
    let tty = std::fs::read_link(format!("/proc/{pid}/fd/0")).ok()?;
    tty.starts_with("/dev/pts").then_some(tty)
}

/// When that terminal was last read from, which is when something was last typed into it.
pub fn terminal_input(pid: u32) -> Option<std::time::SystemTime> {
    std::fs::metadata(terminal_of(pid)?).ok()?.accessed().ok()
}

/// The user `pid` runs as, `None` when it cannot be told.
pub fn owner(pid: u32) -> Option<u32> {
    use std::os::unix::fs::MetadataExt;
    std::fs::metadata(format!("/proc/{pid}"))
        .ok()
        .map(|m| m.uid())
}

pub(crate) fn listening(pid: u32) -> Option<Vec<super::Listening>> {
    let held: HashSet<String> = std::fs::read_dir(format!("/proc/{pid}/fd"))
        .ok()?
        .filter_map(|fd| {
            let to = std::fs::read_link(fd.ok()?.path()).ok()?;
            let inode = to.to_str()?.strip_prefix("socket:[")?.strip_suffix(']')?;
            Some(inode.to_string())
        })
        .collect();
    let table = std::fs::read_to_string("/proc/net/unix").ok()?;
    Some(listening_in(&table, &held))
}

/// `listening` of `/proc/net/unix` as `table`, for a process holding the sockets `held`.
fn listening_in(table: &str, held: &HashSet<String>) -> Vec<super::Listening> {
    // `Num RefCount Protocol Flags Type St Inode Path`; flags `00010000` listen.
    let rows: Vec<(bool, &str, String)> = table
        .lines()
        .filter_map(|l| {
            let f: Vec<&str> = l.split_whitespace().collect();
            (f.len() >= 8).then(|| (f[3] == "00010000", f[6], f[7..].join(" ")))
        })
        .collect();
    let mine = |r: &&(bool, &str, String)| r.0 && held.contains(r.1);
    rows.iter()
        .filter(mine)
        .map(|(_, _, path)| super::Listening {
            path: path.clone(),
            connected: rows.iter().filter(|r| r.2 == *path && !mine(r)).count(),
        })
        .collect()
}

pub(crate) fn mount_namespace(pid: u32) -> Option<String> {
    let link = std::fs::read_link(format!("/proc/{pid}/ns/mnt")).ok()?;
    Some(link.to_str()?.to_string())
}

pub fn environ(pid: u32) -> Option<Vec<u8>> {
    std::fs::read(format!("/proc/{pid}/environ")).ok()
}

pub fn program_file(pid: u32) -> Option<(String, bool)> {
    let p = std::fs::read_link(format!("/proc/{pid}/exe")).ok()?;
    let p = p.to_str()?;
    Some(match p.strip_suffix(" (deleted)") {
        Some(p) => (p.to_string(), true),
        None => (p.to_string(), false),
    })
}

pub fn program_path(pid: u32) -> Option<PathBuf> {
    program_file(pid).map(|(p, _)| p.into())
}

pub fn program_files() -> Vec<PathBuf> {
    pids()
        .filter_map(|p| std::fs::read_link(format!("/proc/{p}/exe")).ok())
        .collect()
}

/// Whether systemd runs the machine. Whether this user's manager answers is asked where programs
/// are run.
pub(crate) fn user_services() -> super::UserServices {
    match Path::new("/run/systemd/system").is_dir() {
        true => super::UserServices::Here,
        false => super::UserServices::Absent,
    }
}

pub fn service_files(home: &Path, config: Option<PathBuf>, role: &str) -> Vec<(PathBuf, String)> {
    let unit = format!("agent-fleet-{role}");
    let user = config.unwrap_or_else(|| home.join(".config"));
    vec![
        (
            user.join(format!("systemd/user/{unit}.service")),
            format!("systemctl --user start {unit}"),
        ),
        // `host-install`'s, with a sealed token.
        (
            PathBuf::from(format!("/etc/systemd/system/{unit}.service")),
            format!("sudo systemctl start {unit}"),
        ),
    ]
}

fn own_unit() -> Option<String> {
    service_unit(&text("/proc/self/cgroup")?)
}

fn unit_of(pid: u32, own: Option<&str>) -> Option<String> {
    unless_own(service_unit(&of(pid, "cgroup")?), own)
}

pub fn services(pids: &[u32]) -> Services {
    let own = own_unit();
    let unit = |&pid: &u32| Some((pid, unit_of(pid, own.as_deref())?));
    pids.iter().filter_map(unit).collect()
}

pub fn memory() -> Memory {
    text("/proc/meminfo")
        .and_then(|s| parse_meminfo(&s))
        .unwrap_or_default()
}

pub fn mounts() -> HashSet<PathBuf> {
    text("/proc/self/mounts")
        .map(|s| parse_mounts(&s))
        .unwrap_or_default()
}

fn filesystem(p: &Path) -> Option<u32> {
    use std::os::unix::ffi::OsStrExt;
    let path = std::ffi::CString::new(p.as_os_str().as_bytes()).ok()?;
    // SAFETY: `statfs` is plain integers, for which all-zero is a value.
    let mut s: libc::statfs = unsafe { std::mem::zeroed() };
    // SAFETY: `path` is NUL-terminated and `s` is a `statfs` the call writes.
    let ok = unsafe { libc::statfs(path.as_ptr(), &mut s) } == 0;
    ok.then_some(s.f_type as u32)
}

const TMPFS_MAGIC: u32 = 0x0102_1994;
/// ext2, ext3 and ext4.
const EXT_MAGIC: u32 = 0xEF53;

pub fn in_memory(p: &Path) -> bool {
    filesystem(p) == Some(TMPFS_MAGIC)
}

/// The filesystems with no reflinks; any other counts as one that may have them.
pub fn frees_its_blocks(p: &Path) -> bool {
    matches!(filesystem(p), Some(EXT_MAGIC | TMPFS_MAGIC))
}

pub fn data_dir(env: &dyn Fn(&str) -> Option<String>) -> Option<PathBuf> {
    super::procfs::xdg_data_dir(env)
}

pub fn has_network_route() -> Option<bool> {
    super::procfs::has_default_route(
        text("/proc/net/route").as_deref(),
        text("/proc/net/ipv6_route").as_deref(),
    )
}

pub(crate) mod groups {
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant};

    use anyhow::{Context, Result, bail};

    use crate::platform::{GroupLimits, SliceMemory};

    /// The most one call of `systemctl` may take.
    const CALL: Duration = Duration::from_secs(10);

    /// Where the user's bus is, for a process that was not told: `None` when it was.
    fn runtime_dir() -> Option<String> {
        if std::env::var_os("XDG_RUNTIME_DIR").is_some() {
            return None;
        }
        // SAFETY: no arguments, no failure.
        let uid = unsafe { libc::getuid() };
        Some(format!("/run/user/{uid}"))
    }

    /// Whether this process is in the scope of an agent's command (`afc-…`, see `limits`).
    pub(crate) fn in_command_scope() -> bool {
        std::fs::read_to_string("/proc/self/cgroup").is_ok_and(|c| command_scope(&c))
    }

    pub(super) fn command_scope(cgroup: &str) -> bool {
        cgroup
            .lines()
            .flat_map(|l| l.split('/'))
            .any(|part| part.starts_with("afc-") && part.ends_with(".scope"))
    }

    /// Move this process into a scope of its own with no limit, beside the slices of the agents,
    /// and have the kernel take it no sooner than any program of the person's.
    pub(crate) fn leave_command_scope(scope: &str) -> Result<()> {
        let pid = std::process::id().to_string();
        // `continue`: a child ended for memory ends that child. A manager older than 253 takes
        // no `OOMPolicy` on a scope, and does nothing for such an end anyway. `TasksMax`: a
        // scope's own default is a share of the machine's.
        let start = |count: &str, policy: &[&str]| {
            let mut args = vec![
                "call",
                "org.freedesktop.systemd1",
                "/org/freedesktop/systemd1",
                "org.freedesktop.systemd1.Manager",
                "StartTransientUnit",
                "ssa(sv)a(sa(sv))",
                scope,
                "fail",
                count,
            ];
            args.extend(policy);
            args.extend(["PIDs", "au", "1", &pid]);
            args.extend(["CollectMode", "s", "inactive-or-failed"]);
            args.extend(["TasksMax", "t", "18446744073709551615", "0"]);
            bounded("busctl", &args)
        };
        match start("4", &["OOMPolicy", "s", "continue"]) {
            Err(e) if format!("{e:#}").contains("OOMPolicy") => start("3", &[])?,
            other => other?,
        };
        let deadline = Instant::now() + CALL;
        while in_command_scope() {
            if Instant::now() >= deadline {
                bail!("the manager took {scope} and this process did not move into it");
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        // Lowering its own number needs no right.
        let _ = std::fs::write("/proc/self/oom_score_adj", "0");
        Ok(())
    }

    /// The command that runs what follows it where [`leave_command_scope`] would put it;
    /// `policy` false for a manager older than 253, which takes no `OOMPolicy` on a scope.
    pub(crate) fn scope_outside(policy: bool) -> Vec<String> {
        let mut all = scope_run();
        if policy {
            all.extend(["-p", "OOMPolicy=continue"].map(String::from));
        }
        all.extend(["-p", "TasksMax=infinity", "--"].map(String::from));
        let score = r#"echo 0 >|/proc/$$/oom_score_adj 2>/dev/null; exec "$@""#;
        all.extend(["sh", "-c", score, "sh"].map(String::from));
        all
    }

    /// `systemd-run` for a scope, as this process can reach the manager.
    fn scope_run() -> Vec<String> {
        let mut all: Vec<String> = Vec::new();
        if let Some(dir) = runtime_dir() {
            all = vec!["env".into(), format!("XDG_RUNTIME_DIR={dir}")];
        }
        let run = ["systemd-run", "--user", "--scope", "--quiet", "--collect"];
        all.extend(run.map(String::from));
        all
    }

    /// The command that runs what follows it in a scope of its own inside `slice`.
    pub(crate) fn scope_in(slice: &str) -> Vec<String> {
        let mut all = scope_run();
        all.extend([format!("--slice={slice}"), "--".into()]);
        all
    }

    fn systemctl(args: &[&str]) -> Result<String> {
        bounded("systemctl", args)
    }

    /// `program --user args`, ended after [`CALL`].
    fn bounded(program: &str, args: &[&str]) -> Result<String> {
        bounded_within(program, args, CALL)
    }

    fn bounded_within(program: &str, args: &[&str], within: Duration) -> Result<String> {
        let mut child = Command::new(program)
            .arg("--user")
            .args(args)
            .envs(runtime_dir().map(|d| ("XDG_RUNTIME_DIR", d)))
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .with_context(|| format!("run {program}"))?;
        let deadline = Instant::now() + within;
        while child
            .try_wait()
            .with_context(|| format!("wait for {program}"))?
            .is_none()
        {
            if Instant::now() >= deadline {
                // The child started above; its end is waited for below.
                let _ = child.kill();
                let _ = child.wait();
                bail!("{program} did not answer in {within:?}");
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        // What these calls print is far under a pipe's size, so none waits for a reader.
        let out = child
            .wait_with_output()
            .with_context(|| format!("read {program}"))?;
        if !out.status.success() {
            bail!("{program}: {}", String::from_utf8_lossy(&out.stderr).trim());
        }
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    }

    /// For a shell's own lines: where the groups are, and the file that names its group.
    pub(crate) fn shell_view() -> (&'static str, &'static str) {
        ("/sys/fs/cgroup", "/proc/$$/cgroup")
    }

    /// The folder of the slice that `slice` is in.
    fn top_folder(slice: &str) -> Option<String> {
        // SAFETY: getuid has no precondition and cannot fail.
        let uid = unsafe { libc::getuid() };
        Some(format!(
            "/sys/fs/cgroup/user.slice/user-{uid}.slice/user@{uid}.service/{}.slice",
            slice.split_once('-')?.0
        ))
    }

    /// The scope of an agent's command this process is in, by name.
    pub(crate) fn own_command_scope() -> Option<String> {
        let groups = std::fs::read_to_string("/proc/self/cgroup").ok()?;
        groups
            .lines()
            .flat_map(|l| l.split('/'))
            .find(|part| command_scope(part))
            .map(str::to_string)
    }

    /// Whether the manager says it ended `scope` for memory since `since` (unix seconds): its
    /// journal keeps that when the scope and its files are gone. `false` too when there is no
    /// journal to read or it does not answer in time: not known. Blocks.
    pub(crate) fn scope_ended_for_memory(scope: &str, since: i64) -> bool {
        let unit = format!("USER_UNIT={scope}");
        let since = format!("--since=@{since}");
        let ask = [
            "-q",
            "-n",
            "1",
            "-o",
            "cat",
            "_COMM=systemd",
            unit.as_str(),
            "UNIT_RESULT=oom-kill",
            since.as_str(),
        ];
        bounded_within("journalctl", &ask, Duration::from_secs(3)).is_ok_and(|out| !out.is_empty())
    }

    /// The most memory `slice` has held since the kernel made it.
    pub(crate) fn peak(slice: &str) -> Option<u64> {
        let file = format!("{}/{slice}/memory.peak", top_folder(slice)?);
        std::fs::read_to_string(file).ok()?.trim().parse().ok()
    }

    /// The memory files of a slice of this user's manager, read where the manager keeps it
    /// (`a-b.slice` is in `a.slice`): no call of the manager.
    pub(crate) fn slice_memory(slice: &str) -> Option<SliceMemory> {
        let top = top_folder(slice)?;
        let text = |file: String| std::fs::read_to_string(file).ok();
        Some(SliceMemory {
            events: text(format!("{top}/{slice}/memory.events"))?,
            local: text(format!("{top}/{slice}/memory.events.local"))?,
            max: text(format!("{top}/{slice}/memory.max"))?,
            all_max: text(format!("{top}/memory.max"))?,
        })
    }

    /// Why no group can be limited here.
    pub(crate) fn unavailable() -> Option<String> {
        if !std::path::Path::new("/sys/fs/cgroup/cgroup.controllers").exists() {
            return Some(
                "this machine has the older layout of control groups (v1 or hybrid)".into(),
            );
        }
        let e = systemctl(&["show", "-p", "Version"]).err()?;
        Some(format!("no user service manager answers ({e:#})"))
    }

    fn property(limit: Option<u64>) -> String {
        limit.map_or("infinity".into(), |n| n.to_string())
    }

    /// Give `group` these limits, whether or not it holds anything yet; nothing is written when
    /// it has them.
    pub(crate) fn limit(group: &str, l: &GroupLimits) -> Result<()> {
        let want = [
            format!("MemoryMax={}", l.memory),
            format!("MemorySwapMax={}", property(l.swap)),
            format!("TasksMax={}", property(l.tasks)),
        ];
        let has = systemctl(&[
            "show",
            group,
            "-p",
            "MemoryMax",
            "-p",
            "MemorySwapMax",
            "-p",
            "TasksMax",
        ])?;
        if want.iter().all(|w| has.lines().any(|h| h == w)) {
            return Ok(());
        }
        let mut args = vec!["set-property", "--runtime", group];
        args.extend(want.iter().map(String::as_str));
        systemctl(&args).map(|_| ())
    }

    /// Whether `group` has a limit on memory now.
    pub(crate) fn limited(group: &str) -> bool {
        systemctl(&["show", group, "-p", "MemoryMax", "--value"])
            .is_ok_and(|v| v.trim().parse::<u64>().is_ok())
    }

    /// Where the kernel keeps `group`; `None`: it holds no group of this name.
    fn folder(group: &str) -> Result<Option<String>> {
        let path = systemctl(&["show", group, "-p", "ControlGroup", "--value"])?;
        let path = path.trim();
        Ok((!path.is_empty()).then(|| format!("/sys/fs/cgroup{path}")))
    }

    /// How many processes of `group` the kernel has ended for memory since it was made.
    pub(crate) fn ended_for_memory(group: &str) -> u64 {
        let Ok(Some(dir)) = folder(group) else {
            return 0;
        };
        std::fs::read_to_string(format!("{dir}/memory.events")).map_or(0, |t| {
            t.lines()
                .find_map(|l| l.strip_prefix("oom_kill "))
                .and_then(|n| n.parse().ok())
                .unwrap_or(0)
        })
    }

    /// The slices whose name starts with `prefix`.
    pub(crate) fn list(prefix: &str) -> Result<Vec<String>> {
        let pattern = format!("{prefix}*.slice");
        let out = systemctl(&[
            "list-units",
            "--all",
            "--type=slice",
            "--no-legend",
            "--plain",
            &pattern,
        ])?;
        Ok(out
            .lines()
            .filter_map(|l| l.split_whitespace().next())
            .map(str::to_string)
            .collect())
    }

    /// Stop `group` and forget its limits, only when the kernel says nothing runs in it:
    /// stopping a slice ends every process in it. `None`: it was kept. Else the most memory it
    /// ever held, in bytes (`memory.peak`; 0 where the kernel has none).
    pub(crate) fn drop_if_empty(group: &str) -> Result<Option<u64>> {
        let mut peak = 0;
        if let Some(dir) = folder(group)? {
            let events = format!("{dir}/cgroup.events");
            let events =
                std::fs::read_to_string(&events).with_context(|| format!("read {events}"))?;
            if !events.lines().any(|l| l == "populated 0") {
                return Ok(None);
            }
            peak = std::fs::read_to_string(format!("{dir}/memory.peak"))
                .ok()
                .and_then(|p| p.trim().parse().ok())
                .unwrap_or(0);
            systemctl(&["stop", group])?;
        }
        systemctl(&["revert", group])?;
        Ok(Some(peak))
    }
}

pub fn mount_id(fd: BorrowedFd<'_>) -> Option<u64> {
    use rustix::fs::{AtFlags, StatxFlags};
    let s = rustix::fs::statx(fd, c"", AtFlags::EMPTY_PATH, StatxFlags::MNT_ID).ok()?;
    (s.stx_mask & StatxFlags::MNT_ID.bits() != 0).then_some(s.stx_mnt_id)
}

/// An `O_PATH` handle opens a folder with no rights on it, and its `/proc` entry changes what is
/// open, not whatever the name leads to by then.
pub fn open_to_owner(parent: BorrowedFd<'_>, name: &CStr, owner: u32) -> std::io::Result<()> {
    use rustix::fs::{Mode, OFlags};
    let flags = OFlags::PATH | OFlags::NOFOLLOW | OFlags::DIRECTORY | OFlags::CLOEXEC;
    let fd = rustix::fs::openat(parent, name, flags, Mode::empty())?;
    let s = rustix::fs::fstat(&fd)?;
    if s.st_uid != owner {
        return Err(std::io::ErrorKind::PermissionDenied.into());
    }
    let mode = std::fs::Permissions::from_mode(s.st_mode & 0o7777 | 0o700);
    std::fs::set_permissions(format!("/proc/self/fd/{}", fd.as_raw_fd()), mode)
}

/// The process of this user that listens on the TCP `port` of this machine.
pub fn listener(port: u16) -> Option<u32> {
    let tables = ["/proc/net/tcp", "/proc/net/tcp6"];
    let sockets: std::collections::HashSet<String> = tables
        .iter()
        .filter_map(|t| std::fs::read_to_string(t).ok())
        .flat_map(|table| {
            table
                .lines()
                .filter_map(|l| {
                    // `sl local rem st tx:rx tr:tm retrnsmt uid timeout inode`; `0A` listens.
                    let f: Vec<&str> = l.split_whitespace().collect();
                    let at = f.get(1)?.rsplit_once(':')?.1;
                    (u16::from_str_radix(at, 16) == Ok(port) && f.get(3) == Some(&"0A"))
                        .then(|| format!("socket:[{}]", f.get(9).copied().unwrap_or_default()))
                })
                .collect::<Vec<_>>()
        })
        .collect();
    std::fs::read_dir("/proc").ok()?.flatten().find_map(|p| {
        let pid: u32 = p.file_name().to_str()?.parse().ok()?;
        let held = std::fs::read_dir(p.path().join("fd")).ok()?.flatten();
        held.filter_map(|fd| std::fs::read_link(fd.path()).ok())
            .any(|to| to.to_str().is_some_and(|to| sockets.contains(to)))
            .then_some(pid)
    })
}

#[cfg(test)]
mod peer_tests {
    #[test]
    fn a_connection_of_this_process_is_this_users_and_a_closed_one_nobodys() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let client = std::net::TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        let (server, peer) = listener.accept().unwrap();
        let ends = (peer, server.local_addr().unwrap());
        let me = std::os::unix::fs::MetadataExt::uid(&std::fs::metadata("/proc/self").unwrap());
        assert_eq!(super::peer_user(ends.0, ends.1), Some(me));
        drop(client);
        // A test beside this one may be starting a program, which holds a copy of the socket
        // until it runs: the close is then a moment late.
        let until = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while super::peer_user(ends.0, ends.1).is_some() && std::time::Instant::now() < until {
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert_eq!(super::peer_user(ends.0, ends.1), None);
    }
}

#[cfg(test)]
mod group_tests {
    #[test]
    fn only_the_scope_of_a_command_is_one_to_leave() {
        let of = |path: &str| super::groups::command_scope(&format!("0::{path}\n"));
        let user = "/user.slice/user-1000.slice/user@1000.service";
        assert!(of(&format!("{user}/af.slice/af-s_1.slice/afc-12-34.scope")));
        for other in [
            "/app.slice/run-r1.scope",
            "/session.slice/session-2.scope",
            "/app.slice/tmux-spawn-afc.scope",
            "/af.slice/af-s_1.slice/afc-1.service",
        ] {
            assert!(!of(&format!("{user}{other}")), "{other}");
        }
    }
}

pub fn power() -> Option<Power> {
    power_in(Path::new("/sys/class/power_supply"))
}

/// The machine's own battery under `dir`: a mouse's, a headset's or a phone's says `scope`
/// `Device`. On battery while one discharges and no supply is online: a weak charger lets a
/// plugged machine discharge. The lowest charge counts where there are two.
fn power_in(dir: &Path) -> Option<Power> {
    let read = |p: &Path, f: &str| std::fs::read_to_string(p.join(f)).map(|s| s.trim().to_string());
    let own: Vec<PathBuf> = std::fs::read_dir(dir)
        .ok()?
        .flatten()
        .map(|e| e.path())
        .filter(|p| !read(p, "scope").is_ok_and(|s| s == "Device"))
        .collect();
    let plugged = own.iter().any(|p| {
        read(p, "type").is_ok_and(|t| t != "Battery") && read(p, "online").is_ok_and(|o| o == "1")
    });
    let batteries: Vec<(bool, u8)> = own
        .iter()
        .filter(|p| read(p, "type").is_ok_and(|t| t == "Battery"))
        .filter_map(|p| {
            let percent = read(p, "capacity").ok()?.parse().ok()?;
            Some((read(p, "status").ok()? == "Discharging", percent))
        })
        .collect();
    Some(Power {
        on_battery: !plugged && batteries.iter().any(|b| b.0),
        percent: batteries.iter().map(|b| b.1).min()?,
    })
}

#[cfg(test)]
mod power_tests {
    use super::*;

    #[test]
    fn the_machines_own_battery_is_read_and_no_peripherals() {
        let dir = tempfile::tempdir().unwrap();
        let supply = |name: &str, files: &[(&str, &str)]| {
            let p = dir.path().join(name);
            std::fs::create_dir_all(&p).unwrap();
            for (f, v) in files {
                std::fs::write(p.join(f), format!("{v}\n")).unwrap();
            }
        };
        supply("AC", &[("type", "Mains"), ("online", "0")]);
        supply(
            "mouse",
            &[
                ("type", "Battery"),
                ("scope", "Device"),
                ("capacity", "3"),
                ("status", "Discharging"),
            ],
        );
        assert_eq!(power_in(dir.path()), None, "a desktop");
        supply(
            "BAT0",
            &[
                ("type", "Battery"),
                ("capacity", "41"),
                ("status", "Discharging"),
            ],
        );
        let on = Power {
            on_battery: true,
            percent: 41,
        };
        assert_eq!(power_in(dir.path()), Some(on));
        std::fs::write(dir.path().join("AC/online"), "1\n").unwrap();
        assert!(!power_in(dir.path()).unwrap().on_battery, "a weak charger");
        std::fs::write(dir.path().join("AC/online"), "0\n").unwrap();
        std::fs::write(dir.path().join("BAT0/status"), "Charging\n").unwrap();
        assert!(!power_in(dir.path()).unwrap().on_battery);
    }
}

#[cfg(test)]
mod socket_tests {
    #[test]
    fn a_listening_socket_is_told_with_its_connections_also_after_its_file_is_gone() {
        let dir = tempfile::tempdir().unwrap();
        let at = dir.path().join("s.sock");
        let path = at.to_str().unwrap().to_string();
        let server = std::os::unix::net::UnixListener::bind(&at).unwrap();
        let seen = || {
            let all = super::listening(std::process::id()).unwrap();
            all.into_iter()
                .find(|l| l.path == path)
                .map(|l| l.connected)
        };
        assert_eq!(seen(), Some(0));
        let client = std::os::unix::net::UnixStream::connect(&at).unwrap();
        assert_eq!(seen(), Some(1), "a connection still waiting to be taken");
        let taken = server.accept().unwrap();
        assert_eq!(seen(), Some(1));
        std::fs::remove_file(&at).unwrap();
        assert_eq!(seen(), Some(1));
        drop((client, taken));
        // A child another test has just forked holds a copy until it execs.
        for _ in 0..100 {
            if seen() == Some(0) {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        assert_eq!(seen(), Some(0));
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn proc_is_another_mount_than_the_root() {
        use std::os::fd::AsFd as _;
        let id = |at: &str| super::mount_id(std::fs::File::open(at).unwrap().as_fd()).unwrap();
        assert_ne!(id("/"), id("/proc"));
    }

    /// What `one_moment` tells, in milliseconds, of a clock that stands but for these steps:
    /// one after each reading of the wall clock or the time since boot, in turn. The wall
    /// clock is 1000 s ahead of the time since boot.
    fn moment(steps: &[i64]) -> Option<(i64, i64)> {
        let (at, turn) = (std::cell::Cell::new(0), std::cell::Cell::new(0));
        let read = || {
            let now = at.get();
            at.set(now + steps.get(turn.get()).unwrap_or(&0));
            turn.set(turn.get() + 1);
            now
        };
        let up = || Some(read() as f64 / 1000.0);
        let wall = || chrono::DateTime::from_timestamp_millis(1_000_000 + read()).unwrap();
        super::one_moment(up, wall)
            .map(|(up, wall)| ((up * 1000.0).round() as i64, wall.timestamp_millis()))
    }

    #[test]
    fn a_pause_between_the_two_clocks_is_seen_and_they_are_read_again() {
        assert_eq!(moment(&[]), Some((0, 1_000_000)));
        assert_eq!(moment(&[0, 20]), Some((0, 1_000_020)), "close enough");
        // The pause of #3096, after the time since boot, and one before it.
        assert_eq!(moment(&[0, 150]), Some((150, 1_000_150)));
        assert_eq!(moment(&[3000]), Some((3000, 1_003_000)));
        // A wall clock set back in between.
        assert_eq!(moment(&[0, -50]), Some((-50, 999_950)));
        // Four pauses, and the fifth try is good.
        let four = [0, 2400, 0].repeat(4);
        assert_eq!(moment(&four), Some((9600, 1_009_600)));
        // A pause at every try: no answer, not a late one.
        assert_eq!(moment(&[0, 2400, 0].repeat(5)), None);
    }
}
