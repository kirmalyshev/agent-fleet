//! Linux: `/proc`, systemd and the XDG folders.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use chrono::{DateTime, Utc};

use super::procfs::{
    parse_btime, parse_glance, parse_meminfo, parse_mounts, parse_stat, service_unit, stat_zombie,
    unless_own,
};
use super::{BootStart, Facts, Glance, Memory, Proc, Services};

pub(super) const FACTS: Facts = Facts {
    expr: "/usr/bin/expr",
    opener: "xdg-open",
    caches: ".cache",
    tmp: &["/tmp"],
    tmpdir_is_apps: false,
    apple_devices: false,
    service_stops_all: true,
    unpacked_debuginfo: false,
    published_only: false,
    maxrss_unit: 1024,
    oom_score: Some("/proc/$$/oom_score_adj"),
};

fn text(path: &str) -> Option<String> {
    std::fs::read_to_string(path).ok()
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

pub fn memory_pressed() -> bool {
    false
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

pub fn argvs(pids: &[u32]) -> Vec<(u32, Vec<String>)> {
    pids.iter().map(|&p| (p, argv(p))).collect()
}

pub fn cwd(pid: u32) -> Option<String> {
    let cwd = std::fs::read_link(format!("/proc/{pid}/cwd")).ok()?;
    Some(cwd.to_string_lossy().into_owned())
}

/// When the terminal on the stdin of `pid` was last read from, which is when something was last
/// typed into it; `None` when it has none or that cannot be told.
pub fn terminal_input(pid: u32) -> Option<std::time::SystemTime> {
    let tty = std::fs::read_link(format!("/proc/{pid}/fd/0")).ok()?;
    if !tty.starts_with("/dev/pts") {
        return None;
    }
    std::fs::metadata(tty).ok()?.accessed().ok()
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
/// Limit groups are the user service manager's slices (cgroup v2).
pub(crate) mod groups {
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant};

    use anyhow::{Context, Result, bail};

    use crate::platform::GroupLimits;

    /// A move into a group is a job the manager runs after it answers.
    const MOVE_WAIT: Duration = Duration::from_secs(5);

    fn run(program: &str, args: &[&str]) -> Result<String> {
        let out = Command::new(program)
            .args(args)
            .stdin(Stdio::null())
            .output()
            .with_context(|| format!("run {program}"))?;
        if !out.status.success() {
            bail!("{program}: {}", String::from_utf8_lossy(&out.stderr).trim());
        }
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    }

    fn systemctl(args: &[&str]) -> Result<String> {
        let mut all = vec!["--user"];
        all.extend(args);
        run("systemctl", &all)
    }

    /// Why no group can be limited here, and the command that would bring it.
    pub(crate) fn unavailable() -> Option<(String, Option<String>)> {
        let e = systemctl(&["show", "-p", "Version"]).err()?;
        // SAFETY: no arguments, no failure.
        let uid = unsafe { libc::getuid() };
        Some((
            format!("no user service manager answers ({e:#})"),
            Some(format!("sudo systemctl restart user@{uid}")),
        ))
    }

    fn set(group: &str, settings: &[String]) -> Result<()> {
        let mut args = vec!["set-property", "--runtime", group];
        args.extend(settings.iter().map(String::as_str));
        systemctl(&args).map(|_| ())
    }

    /// Limit the memory of all that `group` holds, whether or not it holds anything yet.
    pub(crate) fn limit_memory(group: &str, bytes: u64) -> Result<()> {
        set(group, &[format!("MemoryMax={bytes}")])
    }

    /// All of `limits` on `group`, whether or not it holds anything yet.
    pub(crate) fn limit(group: &str, limits: &GroupLimits) -> Result<()> {
        set(
            group,
            &[
                format!("MemoryMax={}", limits.memory),
                format!("MemorySwapMax={}", limits.swap),
                format!("TasksMax={}", limits.tasks),
            ],
        )
    }

    /// Move `pid` into a scope of its own inside `group` and limit the group. The scope first:
    /// a group is then never there and empty, where a sweep would drop it.
    pub(crate) fn enter(pid: u32, group: &str, limits: &GroupLimits) -> Result<()> {
        let scope = format!("{}-{pid}.scope", group.trim_end_matches(".slice"));
        let pid_text = pid.to_string();
        // `continue`: one process ended for memory ends that process, not the whole scope.
        run(
            "busctl",
            &[
                "--user",
                "call",
                "org.freedesktop.systemd1",
                "/org/freedesktop/systemd1",
                "org.freedesktop.systemd1.Manager",
                "StartTransientUnit",
                "ssa(sv)a(sa(sv))",
                &scope,
                "fail",
                "3",
                "PIDs",
                "au",
                "1",
                &pid_text,
                "Slice",
                "s",
                group,
                "OOMPolicy",
                "s",
                "continue",
                "0",
            ],
        )?;
        let deadline = Instant::now() + MOVE_WAIT;
        while !std::fs::read_to_string(format!("/proc/{pid}/cgroup"))
            .is_ok_and(|c| c.contains(&scope))
        {
            if Instant::now() >= deadline {
                bail!("the manager took the scope and {pid} did not move into it");
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        limit(group, limits)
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
        let path = systemctl(&["show", group, "-p", "ControlGroup", "--value"])?;
        let path = path.trim();
        let mut peak = 0;
        // No path: the kernel holds no group of this name, so nothing runs in it.
        if !path.is_empty() {
            let events = format!("/sys/fs/cgroup{path}/cgroup.events");
            let events =
                std::fs::read_to_string(&events).with_context(|| format!("read {events}"))?;
            if !events.lines().any(|l| l == "populated 0") {
                return Ok(None);
            }
            peak = std::fs::read_to_string(format!("/sys/fs/cgroup{path}/memory.peak"))
                .ok()
                .and_then(|p| p.trim().parse().ok())
                .unwrap_or(0);
            systemctl(&["stop", group])?;
        }
        systemctl(&["revert", group])?;
        Ok(Some(peak))
    }
}
