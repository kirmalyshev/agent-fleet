//! macOS: `ps`, `lsof`, `launchctl` and the kernel's own calls.

use std::collections::{HashMap, HashSet};
use std::ffi::{CStr, OsStr};
use std::os::fd::BorrowedFd;
use std::path::{Path, PathBuf};
use std::process::Command;

use chrono::{DateTime, Utc};

use super::tools::{
    launchd_domain_pids, launchd_pids, launchd_units, lsof_cwd, lsof_stdin, output, output_within,
    parse_lstart, parse_pmset, parse_ps, parse_swapusage, parse_vm_stat, pressure_is_high, ps_argv,
    ps_argvs,
};
use super::{BootStart, Facts, Glance, Held, Memory, Proc, Services};

/// Not told here.
pub(crate) fn peer_user(_: std::net::SocketAddr, _: std::net::SocketAddr) -> Option<u32> {
    None
}

pub(super) const FACTS: Facts = Facts {
    expr: "/bin/expr",
    opener: "open",
    caches: "Library/Caches",
    tool_caches: &[
        ("Library/Caches/CocoaPods", Held::OpenFile),
        ("Library/Caches/Homebrew", Held::OpenFile),
        ("Library/Caches/Yarn", Held::OpenFile),
        ("Library/Caches/go-build", Held::OpenFile),
        ("Library/Caches/node-gyp", Held::OpenFile),
        ("Library/Caches/org.swift.swiftpm", Held::OpenFile),
        ("Library/Caches/pip", Held::OpenFile),
        ("Library/Caches/pnpm", Held::OpenFile),
        (".cache/pre-commit", Held::OpenFile),
        (".npm/_cacache", Held::OpenFile),
        (
            "Library/Developer/CoreSimulator/Caches",
            Held::BootedOrBuild,
        ),
        (
            "Library/Developer/Xcode/DerivedData/ModuleCache.noindex",
            Held::Build,
        ),
    ],
    socket_path_max: 103,
    tmp: &["/tmp", "/private/tmp"],
    tmpdir_is_apps: true,
    apple_devices: true,
    service_stops_all: false,
    unpacked_debuginfo: true,
    published_only: true,
    download: if cfg!(target_arch = "aarch64") {
        Some("agent-fleet-aarch64-apple-darwin")
    } else {
        None
    },
    maxrss_unit: 1,
    oom_score: None,
    lower_shell: Some(super::REPLACE_SHELL),
    lower_replaces_shell: true,
    // Not `ps -o pri`: the processor time just used lowers that one (#2481).
    lower_check: "{exe} lower-check $$",
};

/// The highest base priority among the threads of `pid`, a process of the same user.
pub fn base_priority(pid: u32) -> Option<i32> {
    /// `PROC_PIDLISTTHREADS`, which `libc` does not name.
    const THREADS: i32 = 6;
    let pid = i32::try_from(pid).ok()?;
    let mut ids = [0u64; 64];
    let room = std::mem::size_of_val(&ids) as i32;
    // SAFETY: the kernel writes at most `room` bytes into `ids`, plain integers.
    let got = unsafe { libc::proc_pidinfo(pid, THREADS, 0, ids.as_mut_ptr().cast(), room) };
    ids[..usize::try_from(got).unwrap_or(0) / 8]
        .iter()
        .filter_map(|&id| {
            // SAFETY: plain integers and bytes; the kernel writes at most `want` bytes.
            unsafe {
                let mut info: libc::proc_threadinfo = std::mem::zeroed();
                let want = std::mem::size_of_val(&info) as i32;
                let at = std::ptr::from_mut(&mut info).cast();
                let got = libc::proc_pidinfo(pid, libc::PROC_PIDTHREADINFO, id, at, want);
                (got == want).then_some(info.pth_priority)
            }
        })
        .max()
}

/// The QoS clamp every child inherits. `taskpolicy` becomes `program`, by the same pid. A
/// program that is not there is started as it is, so that it fails as it always did.
pub fn lower_command(program: &OsStr) -> Command {
    let path = Path::new(program);
    let found = if path.components().count() > 1 || path.is_absolute() {
        path.is_file()
    } else {
        std::env::var_os("PATH")
            .is_some_and(|dirs| std::env::split_paths(&dirs).any(|d| d.join(path).is_file()))
    };
    if !found {
        return Command::new(program);
    }
    let mut c = Command::new("/usr/sbin/taskpolicy");
    c.args(["-c", "utility"]).arg(program);
    c
}

/// One `ps` call for the whole table; `comm` gives no cwd, so `cwd`/`deleted` stay empty.
/// `launchctl list` names the launchd jobs their pids belong to.
pub fn processes() -> HashMap<u32, Proc> {
    let mut all = output(
        "ps",
        &["-axo", "pid=,ppid=,pgid=,rss=,time=,lstart=,stat=,args="],
    )
    .map(|s| parse_ps(&s))
    .unwrap_or_default();
    for (pid, unit) in units() {
        if let Some(p) = all.get_mut(&pid) {
            p.service = Some(unit);
        }
    }
    // `ps` has no session here. One that cannot be told is none.
    for (&pid, p) in &mut all {
        // SAFETY: getsid only looks the number up.
        let sid = unsafe { libc::getsid(pid as i32) };
        p.sid = u32::try_from(sid).ok().filter(|&s| s > 0);
    }
    all
}

fn units() -> Services {
    output("launchctl", &["list"])
        .map(|s| launchd_units(&s))
        .unwrap_or_default()
}

pub fn started(pid: u32) -> Option<DateTime<Utc>> {
    let out = std::process::Command::new("ps")
        .args(["-o", "lstart=", "-p", &pid.to_string()])
        .output()
        .ok()?;
    parse_lstart(String::from_utf8_lossy(&out.stdout).trim())
}

pub fn terminal_front(pid: u32) -> Option<u32> {
    let out = output("ps", &["-o", "tpgid=", "-p", &pid.to_string()])?;
    out.trim().parse::<u32>().ok().filter(|&g| g > 0)
}

pub fn started_beside_files(pid: u32) -> Option<DateTime<Utc>> {
    // Kept as the clock read at the start, to the microsecond.
    started_exact(pid)
}

/// What the kernel says of `pid`. Only for a process of the same user: `ps` may read any.
fn bsd_info(pid: u32) -> Option<libc::proc_bsdinfo> {
    // SAFETY: `proc_pidinfo` writes at most `want` bytes into `info`, plain integers.
    unsafe {
        let mut info: libc::proc_bsdinfo = std::mem::zeroed();
        let want = std::mem::size_of::<libc::proc_bsdinfo>() as i32;
        let got = libc::proc_pidinfo(
            pid as i32,
            libc::PROC_PIDTBSDINFO,
            0,
            &mut info as *mut _ as *mut libc::c_void,
            want,
        );
        (got == want).then_some(info)
    }
}

/// Only for a process of the same user, as [`bsd_info`].
pub fn started_exact(pid: u32) -> Option<DateTime<Utc>> {
    let info = bsd_info(pid)?;
    DateTime::from_timestamp(
        info.pbi_start_tvsec as i64,
        (info.pbi_start_tvusec as u32).saturating_mul(1_000),
    )
}

pub fn memory_pressed() -> bool {
    pressure_is_high(sysctl_u64("kern.memorystatus_vm_pressure_level"))
}

pub fn memory_word() -> super::MemoryWord {
    sysctl_u64("kern.memorystatus_vm_pressure_level")
        .and_then(|l| u32::try_from(l).ok())
        .map_or(super::MemoryWord::Silent, super::MemoryWord::Level)
}

/// The footprint, as Activity Monitor shows it: with what is compressed and swapped.
pub fn memory_held(pid: u32) -> Option<u64> {
    // SAFETY: the kernel writes one `rusage_info_v0`, plain integers, for this flavor.
    unsafe {
        let mut info: libc::rusage_info_v0 = std::mem::zeroed();
        let at = std::ptr::from_mut(&mut info).cast::<libc::rusage_info_t>();
        (libc::proc_pid_rusage(i32::try_from(pid).ok()?, libc::RUSAGE_INFO_V0, at) == 0)
            .then_some(info.ri_phys_footprint)
    }
}

/// An app by its own name with all its helpers, any other program by its file's.
pub fn program_name(pid: u32) -> Option<String> {
    let mut path = [0u8; libc::PROC_PIDPATHINFO_MAXSIZE as usize];
    // SAFETY: the kernel writes at most the given length into `path`.
    let got = unsafe {
        let at = path.as_mut_ptr().cast();
        libc::proc_pidpath(i32::try_from(pid).ok()?, at, path.len() as u32)
    };
    let path = path.get(..usize::try_from(got).ok()?)?;
    super::tools::name_of_path(&String::from_utf8_lossy(path))
}

// macOS adds swap files as it goes: seen 90% full with a fifth to a third of memory free.
pub fn full_swap_is_a_shortage() -> bool {
    false
}

pub fn boot_start(_: u32) -> Option<BootStart> {
    None
}

/// The name is argv[0]'s, as `ps` gives it: the kernel's own is that of the file behind a link,
/// and Claude Code's is called by its version.
pub fn glance(pid: u32) -> Option<Glance> {
    let info = bsd_info(pid)?;
    let zombie = info.pbi_status == libc::SZOMB;
    // One that has exited has no arguments left.
    let name = match args_and_environ(pid) {
        Some((argc, rest)) if argc > 0 => {
            let argv0 = rest.split(|&b| b == 0).next()?;
            let argv0 = String::from_utf8_lossy(argv0);
            let base = argv0.rsplit('/').next()?;
            base.trim_start_matches('-').to_string()
        }
        _ if zombie => String::new(),
        _ => return None,
    };
    Some(Glance {
        name,
        zombie,
        ppid: info.pbi_ppid,
    })
}

pub fn argv(pid: u32) -> Vec<String> {
    ps_argv(pid)
}

pub fn argvs(pids: &[u32]) -> Vec<(u32, Vec<String>)> {
    ps_argvs(pids)
}

pub fn cwd(pid: u32) -> Option<String> {
    lsof_cwd(pid)
}

/// When the terminal on the stdin of `pid` was last read from; `None` when it has none or that
/// cannot be told.
///
/// The time is the start of the latest `read`, not the last input: macOS stamps it before any
/// input arrives (xnu `devfsspec_read`, #1946). For a shell waiting at its prompt it is not
/// before the last input, as the shell read again after it; for a program still in its first
/// read it is. A shell that starts a read again without input looks typed into, which keeps
/// what a caller would delete.
pub fn terminal_input(pid: u32) -> Option<std::time::SystemTime> {
    std::fs::metadata(terminal_of(pid)?).ok()?.accessed().ok()
}

/// The terminal on the stdin of `pid`, `None` when it has none or that cannot be told.
pub fn terminal_of(pid: u32) -> Option<std::path::PathBuf> {
    let tty = std::path::PathBuf::from(lsof_stdin(pid)?);
    tty.to_str()?.starts_with("/dev/tty").then_some(tty)
}

pub fn owner(_: u32) -> Option<u32> {
    None
}

/// Those of the system's own programs, `/bin/sh` among them, and only with System Integrity
/// Protection on: what `environ` gives is then empty.
pub fn hides_environments() -> bool {
    true
}

/// `PROC_FLAG_CONTROLT` of `sys/proc_info.h`: it has a controlling terminal.
const CONTROLT: u32 = 0x80;

/// Only for a process of the same user, as [`bsd_info`].
pub fn has_terminal(pid: u32) -> Option<bool> {
    let info = bsd_info(pid)?;
    Some(info.pbi_flags & CONTROLT != 0 || !matches!(info.e_tdev, 0 | u32::MAX))
}

pub fn on_terminal(pid: u32) -> Option<bool> {
    has_terminal(pid)
}

/// launchd keeps its jobs by domain, and `list` shows those of one.
pub fn service_pids() -> Option<HashSet<u32>> {
    let mut all = launchd_pids(&output("launchctl", &["list"])?);
    // SAFETY: getuid has no precondition and cannot fail.
    let uid = unsafe { libc::getuid() };
    for domain in [format!("gui/{uid}"), format!("user/{uid}"), "system".into()] {
        all.extend(launchd_domain_pids(&output(
            "launchctl",
            &["print", &domain],
        )?)?);
    }
    Some(all)
}

pub(crate) fn listening(_: u32) -> Option<Vec<super::Listening>> {
    None
}

pub(crate) fn mount_namespace(_: u32) -> Option<String> {
    None
}

/// `kern.procargs2` of `pid`: `argc`, the exec path (NUL padded), the `argc` argv strings, then
/// the environment to the blob's end. Gives `argc` and what stands after the path.
fn args_and_environ(pid: u32) -> Option<(usize, Vec<u8>)> {
    let mut mib = [libc::CTL_KERN, libc::KERN_PROCARGS2, pid as i32];
    let mut size = 0usize;
    // SAFETY: sysctl with a null oldp only sizes the buffer; the second call fills it.
    let r = unsafe {
        libc::sysctl(
            mib.as_mut_ptr(),
            mib.len() as u32,
            std::ptr::null_mut(),
            &mut size,
            std::ptr::null_mut(),
            0,
        )
    };
    if r != 0 || size == 0 {
        return None;
    }
    let mut buf = vec![0u8; size];
    let r = unsafe {
        libc::sysctl(
            mib.as_mut_ptr(),
            mib.len() as u32,
            buf.as_mut_ptr().cast(),
            &mut size,
            std::ptr::null_mut(),
            0,
        )
    };
    if r != 0 {
        return None;
    }
    let argc = i32::from_ne_bytes(buf.get(..4)?.try_into().ok()?).max(0) as usize;
    let mut rest = &buf[4..];
    let e = rest.iter().position(|&b| b == 0)? + 1;
    rest = &rest[e..];
    while rest.first() == Some(&0) {
        rest = &rest[1..];
    }
    Some((argc, rest.to_vec()))
}

pub fn environ(pid: u32) -> Option<Vec<u8>> {
    let (argc, all) = args_and_environ(pid)?;
    let mut rest = &all[..];
    for _ in 0..argc {
        let e = rest.iter().position(|&b| b == 0)? + 1;
        rest = &rest[e..];
    }
    Some(rest.to_vec())
}

pub fn program_file(_: u32) -> Option<(String, bool)> {
    None
}

pub fn program_path(pid: u32) -> Option<PathBuf> {
    use std::os::unix::ffi::OsStringExt;
    let mut buf = vec![0u8; libc::PROC_PIDPATHINFO_MAXSIZE as usize];
    // SAFETY: the call writes at most `buf.len()` bytes into `buf`.
    let n = unsafe { libc::proc_pidpath(pid as i32, buf.as_mut_ptr().cast(), buf.len() as u32) };
    buf.truncate(usize::try_from(n).ok().filter(|n| *n > 0)?);
    Some(std::ffi::OsString::from_vec(buf).into())
}

pub fn program_files() -> Vec<PathBuf> {
    Vec::new()
}

pub(crate) fn user_services() -> super::UserServices {
    super::UserServices::NotYet
}

pub fn service_files(home: &Path, _config: Option<PathBuf>, role: &str) -> Vec<(PathBuf, String)> {
    let file = home.join(format!("Library/LaunchAgents/agent-fleet.{role}.plist"));
    let start = format!("launchctl load '{}'", file.display());
    vec![(file, start)]
}

pub fn services(pids: &[u32]) -> Services {
    let mut units = units();
    units.retain(|pid, _| pids.contains(pid));
    units
}

/// The kernel's own calls: a machine that is short may not start a program. The programs that
/// say the same stand in where a call fails.
pub fn memory() -> Memory {
    let used = memory_in_use().or_else(|| parse_vm_stat(&output("vm_stat", &[])?));
    let swap =
        swap_in_use().or_else(|| parse_swapusage(&output("sysctl", &["-n", "vm.swapusage"])?));
    let (swap_used, swap_total) = swap.unwrap_or((0, 0));
    Memory {
        used: used.unwrap_or(0),
        total: sysctl_u64("hw.memsize").unwrap_or(0),
        swap_used,
        swap_total,
    }
}

pub fn booted_at() -> Option<DateTime<Utc>> {
    // SAFETY: sysctlbyname writes the value and length of the type passed here.
    let at = unsafe {
        let mut at: libc::timeval = std::mem::zeroed();
        let mut len = std::mem::size_of::<libc::timeval>();
        (libc::sysctlbyname(
            c"kern.boottime".as_ptr(),
            &mut at as *mut libc::timeval as *mut libc::c_void,
            &mut len,
            std::ptr::null_mut(),
            0,
        ) == 0)
            .then_some(at)?
    };
    DateTime::from_timestamp(at.tv_sec, 0)
}

/// What `parse_vm_stat` sums: active, wired and what the compressor holds.
// `libc` points to a crate of its own for the Mach calls; the one here is all that is needed.
#[allow(deprecated)]
fn memory_in_use() -> Option<u64> {
    // A port each call would be one more to give back.
    static HOST: std::sync::OnceLock<libc::mach_port_t> = std::sync::OnceLock::new();
    // SAFETY: the kernel writes at most `count` words into `stats`, plain integers; sysconf only
    // reads configuration.
    let (stats, page) = unsafe {
        let host = *HOST.get_or_init(|| libc::mach_host_self());
        let mut stats: libc::vm_statistics64 = std::mem::zeroed();
        let mut count = libc::HOST_VM_INFO64_COUNT;
        let at = std::ptr::from_mut(&mut stats).cast();
        if libc::host_statistics64(host, libc::HOST_VM_INFO64, at, &mut count) != 0 {
            return None;
        }
        (stats, libc::sysconf(libc::_SC_PAGESIZE))
    };
    let pages = u64::from(stats.active_count)
        + u64::from(stats.wire_count)
        + u64::from(stats.compressor_page_count);
    Some(pages * u64::try_from(page).ok()?)
}

/// Used and total bytes of swap.
fn swap_in_use() -> Option<(u64, u64)> {
    // SAFETY: the kernel writes at most `len` bytes into `swap`, plain integers.
    unsafe {
        let mut swap: libc::xsw_usage = std::mem::zeroed();
        let mut len = std::mem::size_of_val(&swap);
        let at = std::ptr::from_mut(&mut swap).cast();
        let name = c"vm.swapusage".as_ptr();
        (libc::sysctlbyname(name, at, &mut len, std::ptr::null_mut(), 0) == 0)
            .then_some((swap.xsu_used, swap.xsu_total))
    }
}

fn sysctl_u64(name: &str) -> Option<u64> {
    let c = std::ffi::CString::new(name).ok()?;
    // SAFETY: sysctlbyname writes the value and length of the type passed here.
    unsafe {
        let mut value: u64 = 0;
        let mut len = std::mem::size_of::<u64>();
        (libc::sysctlbyname(
            c.as_ptr(),
            &mut value as *mut u64 as *mut libc::c_void,
            &mut len,
            std::ptr::null_mut(),
            0,
        ) == 0)
            .then_some(value)
    }
}

/// `getmntinfo(MNT_NOWAIT)` asks no filesystem anything.
pub fn mounts() -> HashSet<PathBuf> {
    use std::os::unix::ffi::OsStrExt;
    let mut buf: *mut libc::statfs = std::ptr::null_mut();
    // SAFETY: on success `buf` points at `n` statfs records in libc's own buffer, valid
    // until the next getmntinfo call; they are copied out before this returns.
    let n = unsafe { libc::getmntinfo(&mut buf, libc::MNT_NOWAIT) };
    if n <= 0 || buf.is_null() {
        return HashSet::new();
    }
    let all = unsafe { std::slice::from_raw_parts(buf, n as usize) };
    all.iter()
        .map(|m| {
            // SAFETY: f_mntonname is a NUL-terminated C string the kernel filled.
            let c = unsafe { std::ffi::CStr::from_ptr(m.f_mntonname.as_ptr()) };
            PathBuf::from(std::ffi::OsStr::from_bytes(c.to_bytes()))
        })
        .collect()
}

/// APFS clones share blocks, and `uv` and `bun` clone by default (#2102).
pub fn frees_its_blocks(_: &Path) -> bool {
    false
}

/// macOS keeps no temp dir in memory.
pub fn in_memory(_: &Path) -> bool {
    false
}

pub fn data_dir(env: &dyn Fn(&str) -> Option<String>) -> Option<PathBuf> {
    let home = env("HOME").filter(|h| Path::new(h).is_absolute())?;
    Some(Path::new(&home).join("Library/Application Support/agent-fleet"))
}

pub fn has_network_route() -> Option<bool> {
    output("netstat", &["-rn"]).map(|s| super::tools::has_default_route(&s))
}

pub(crate) mod groups {
    use anyhow::{Result, bail};

    use crate::platform::{GroupLimits, SliceMemory};

    const NONE: &str = "macOS has no limits for groups of processes";

    /// No groups here: the line is never written.
    pub(crate) fn shell_view() -> (&'static str, &'static str) {
        ("", "")
    }

    pub(crate) fn own_command_scope() -> Option<String> {
        None
    }

    pub(crate) fn scope_ended_for_memory(_scope: &str, _since: i64) -> bool {
        false
    }

    pub(crate) fn peak(_slice: &str) -> Option<u64> {
        None
    }

    pub(crate) fn slice_memory(_slice: &str) -> Option<SliceMemory> {
        None
    }

    pub(crate) fn unavailable() -> Option<String> {
        Some(NONE.into())
    }

    pub(crate) fn limit(_group: &str, _limits: &GroupLimits) -> Result<()> {
        bail!(NONE)
    }

    pub(crate) fn in_command_scope() -> bool {
        false
    }

    pub(crate) fn leave_command_scope(_scope: &str) -> Result<()> {
        bail!(NONE)
    }

    pub(crate) fn scope_outside(_policy: bool) -> Vec<String> {
        Vec::new()
    }

    pub(crate) fn scope_in(_group: &str) -> Vec<String> {
        Vec::new()
    }

    pub(crate) fn limited(_group: &str) -> bool {
        false
    }

    pub(crate) fn ended_for_memory(_group: &str) -> u64 {
        0
    }

    pub(crate) fn list(_prefix: &str) -> Result<Vec<String>> {
        Ok(Vec::new())
    }

    pub(crate) fn drop_if_empty(_group: &str) -> Result<Option<u64>> {
        Ok(None)
    }
}

/// Not asked here: the device alone tells a mount.
pub fn mount_id(_: BorrowedFd<'_>) -> Option<u64> {
    None
}

/// macOS opens no folder without the right to read it, so the change is by name inside the open
/// parent, which follows no link.
pub fn open_to_owner(parent: BorrowedFd<'_>, name: &CStr, owner: u32) -> std::io::Result<()> {
    use rustix::fs::{AtFlags, FileType, Mode};
    let s = rustix::fs::statat(parent, name, AtFlags::SYMLINK_NOFOLLOW)?;
    if s.st_uid != owner || !FileType::from_raw_mode(s.st_mode).is_dir() {
        return Err(std::io::ErrorKind::PermissionDenied.into());
    }
    let mode = Mode::from_raw_mode(s.st_mode & 0o7777 | 0o700);
    Ok(rustix::fs::chmodat(
        parent,
        name,
        mode,
        AtFlags::SYMLINK_NOFOLLOW,
    )?)
}

/// The process of this user that listens on the TCP `port` of this machine, as `lsof` says.
pub fn listener(port: u16) -> Option<u32> {
    let out = std::process::Command::new("/usr/sbin/lsof")
        .args(["-nP", "-t", "-sTCP:LISTEN", &format!("-iTCP:{port}")])
        .output()
        .ok()?;
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .next()?
        .trim()
        .parse()
        .ok()
}

pub fn power() -> Option<crate::platform::Power> {
    let within = std::time::Duration::from_secs(5);
    output_within("pmset", &["-g", "batt"], within).and_then(|s| parse_pmset(&s))
}

#[cfg(test)]
mod tests {
    /// #3161: the calls stand for the programs, so both say the same but for what changes between.
    #[test]
    fn the_calls_and_the_programs_give_the_same_memory_and_swap() {
        use super::*;
        let total = sysctl_u64("hw.memsize").unwrap();
        let near = |a: u64, b: u64| a.abs_diff(b) <= total / 10;
        let called = memory_in_use().unwrap();
        let said = parse_vm_stat(&output("vm_stat", &[]).unwrap()).unwrap();
        assert!(near(called, said), "{called} {said} of {total}");
        let called = swap_in_use().unwrap();
        let said = parse_swapusage(&output("sysctl", &["-n", "vm.swapusage"]).unwrap()).unwrap();
        assert!(near(called.0, said.0), "{called:?} {said:?}");
        assert!(near(called.1, said.1), "{called:?} {said:?}");
        assert_eq!(program_name(1).as_deref(), Some("launchd"));
    }

    /// A level that cannot be read says nothing, so a name the system refused would go unseen.
    #[test]
    fn this_mac_says_its_memory_pressure_level() {
        let level = super::sysctl_u64("kern.memorystatus_vm_pressure_level");
        assert!(matches!(level, Some(1 | 2 | 4)), "{level:?}");
    }

    /// #2481: how a lowered program is started, which a runner that is itself lowered cannot
    /// show by any priority.
    #[test]
    fn a_lowered_program_starts_under_taskpolicy_and_another_as_it_is() {
        let start = |lower: bool| {
            let mut c = crate::platform::class_command("sh".as_ref(), lower);
            c.arg("-c");
            let mut said = vec![c.get_program().to_owned()];
            said.extend(c.get_args().map(ToOwned::to_owned));
            said
        };
        let clamped = ["/usr/sbin/taskpolicy", "-c", "utility", "sh", "-c"];
        assert_eq!(start(true), clamped);
        assert_eq!(start(false), ["sh", "-c"]);
    }

    /// #2481: the answer is read off this process, and there is none for one that is not there.
    #[test]
    fn a_base_priority_is_read_only_of_a_process_that_is_there() {
        assert!(super::base_priority(std::process::id()).is_some());
        assert_eq!(super::base_priority(u32::MAX), None);
    }

    /// #3083: the kernel's flag by itself, as `has_terminal` has a second proof beside it.
    #[test]
    fn the_flag_of_a_terminal_is_set_only_on_a_process_that_has_one() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("pid");
        let mut on = std::process::Command::new("/usr/bin/script")
            .args(["-q", "/dev/null", "/bin/sh", "-c"])
            .args(["echo $$ > \"$0\"; sleep 60; :".as_ref(), file.as_os_str()])
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .spawn()
            .unwrap();
        let mut off = std::process::Command::new("/usr/bin/perl");
        off.args(["-MPOSIX", "-e", "POSIX::setsid(); sleep 60"]);
        let mut off = off.spawn().unwrap();
        let flag = |pid: u32| super::bsd_info(pid).map(|i| i.pbi_flags & super::CONTROLT != 0);
        // SAFETY: getsid only looks the number up.
        let own = |pid: u32| unsafe { libc::getsid(pid as i32) } == pid as i32;
        let shell = (0..3000).find_map(|_| {
            std::thread::sleep(std::time::Duration::from_millis(20));
            let said = std::fs::read_to_string(&file).ok()?;
            let pid = said.strip_suffix('\n')?.parse::<u32>().ok()?;
            own(off.id()).then_some(pid)
        });
        let got = shell.map(|pid| (flag(pid), flag(off.id())));
        if let Some(pid) = shell {
            // SAFETY: the shell started above, the leader of a session of its own.
            unsafe { libc::kill(-(pid as i32), libc::SIGKILL) };
        }
        for child in [&mut on, &mut off] {
            let _ = child.kill();
            child.wait().unwrap();
        }
        assert_eq!(
            got,
            Some((Some(true), Some(false))),
            "on a terminal, without one"
        );
    }

    /// #3083: a job of launchd is told from one of an agent by launchd's own word, so that word
    /// has to name every one. Only on GitHub's Mac: it adds a job, and removes that one.
    #[test]
    fn launchd_names_every_job_it_runs() {
        if std::env::var_os("GITHUB_ACTIONS").is_none() {
            return;
        }
        let label = format!("test.fleet-3083.{}", std::process::id());
        let ctl = |args: &[&str]| super::output("launchctl", args);
        ctl(&["submit", "-l", &label, "--", "/bin/sh", "-c", "sleep 60; :"]).unwrap();
        let ours = || {
            let list = ctl(&["list"])?;
            let row = list.lines().find(|l| l.ends_with(&label))?;
            row.split('\t').next()?.parse::<u32>().ok()
        };
        let began = std::time::Instant::now();
        let pid = loop {
            match ours() {
                Some(pid) => break Some(pid),
                None if began.elapsed().as_secs() > 60 => break None,
                None => std::thread::sleep(std::time::Duration::from_millis(100)),
            }
        };
        // Before the list, so that one started in between is not missed.
        let all = super::processes();
        let named = super::service_pids();
        ctl(&["remove", &label]);
        let named = named.expect("each domain of launchd answers");
        assert!(named.contains(&pid.expect("the job runs")));
        // The system's own programs under pid 1: nobody else starts them. The services inside
        // an app or a framework (`.xpc`), and an app's extensions (`.appex`: widgets, intents,
        // voices), are named to that app alone.
        let missing: Vec<_> = (all.iter())
            .filter(|(pid, p)| p.ppid == 1 && !p.zombie && !named.contains(pid))
            .filter(|(pid, _)| super::bsd_info(**pid).is_some())
            .filter_map(|(pid, _)| super::program_path(*pid))
            .filter(|p| p.starts_with("/System") || p.starts_with("/usr/libexec"))
            .filter(|p| {
                ![".xpc/", ".appex/"]
                    .iter()
                    .any(|s| p.to_string_lossy().contains(s))
            })
            .collect();
        assert!(missing.is_empty(), "not named: {missing:?}");
    }
}
