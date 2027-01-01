//! Any other Unix: what `ps` and `lsof` say, and nothing else. To support one, copy this file.

use std::collections::{HashMap, HashSet};
use std::ffi::CStr;
use std::os::fd::BorrowedFd;
use std::path::{Path, PathBuf};

use chrono::{DateTime, Utc};

use super::tools::{lsof_cwd, ps_argv, ps_argvs};
use super::{BootStart, Facts, Glance, Memory, Proc, Services};

/// Not told here.
pub(crate) fn peer_user(_: std::net::SocketAddr, _: std::net::SocketAddr) -> Option<u32> {
    None
}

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
    download: None,
    maxrss_unit: 1024,
    oom_score: None,
    lower_shell: None,
    lower_replaces_shell: false,
    lower_check: "",
};

/// macOS only: Linux asks `nice`.
pub fn base_priority(_: u32) -> Option<i32> {
    None
}

pub fn lower_command(program: &std::ffi::OsStr) -> std::process::Command {
    std::process::Command::new(program)
}

pub fn processes() -> HashMap<u32, Proc> {
    HashMap::new()
}

pub fn terminal_front(_: u32) -> Option<u32> {
    None
}

pub fn started(_: u32) -> Option<DateTime<Utc>> {
    None
}

pub fn started_exact(_: u32) -> Option<DateTime<Utc>> {
    None
}

pub fn started_beside_files(_: u32) -> Option<DateTime<Utc>> {
    None
}

pub fn memory_pressed() -> bool {
    false
}

pub fn memory_word() -> super::MemoryWord {
    super::MemoryWord::Silent
}

pub fn memory_held(_: u32) -> Option<u64> {
    None
}

pub fn program_name(_: u32) -> Option<String> {
    None
}

pub fn full_swap_is_a_shortage() -> bool {
    true
}

pub fn booted_at() -> Option<chrono::DateTime<chrono::Utc>> {
    None
}

pub fn boot_start(_: u32) -> Option<BootStart> {
    None
}

pub fn glance(_: u32) -> Option<Glance> {
    None
}

pub fn argv(pid: u32) -> Vec<String> {
    ps_argv(pid)
}

pub fn hides_environments() -> bool {
    false
}

pub fn has_terminal(_: u32) -> Option<bool> {
    None
}

pub fn on_terminal(_: u32) -> Option<bool> {
    None
}

pub fn service_pids() -> Option<std::collections::HashSet<u32>> {
    None
}

pub fn argvs(pids: &[u32]) -> Vec<(u32, Vec<String>)> {
    ps_argvs(pids)
}

pub fn cwd(pid: u32) -> Option<String> {
    lsof_cwd(pid)
}

/// When the terminal of `pid` was last read from, which is when something was last typed into
/// it; `None` when it has no terminal or that cannot be told.
pub fn terminal_input(_: u32) -> Option<std::time::SystemTime> {
    None
}

pub fn terminal_of(_: u32) -> Option<PathBuf> {
    None
}

pub fn owner(_: u32) -> Option<u32> {
    None
}

pub(crate) fn listening(_: u32) -> Option<Vec<super::Listening>> {
    None
}

pub(crate) fn mount_namespace(_: u32) -> Option<String> {
    None
}

pub fn environ(_: u32) -> Option<Vec<u8>> {
    None
}

pub fn program_file(_: u32) -> Option<(String, bool)> {
    None
}

pub fn program_path(_: u32) -> Option<PathBuf> {
    None
}

pub fn program_files() -> Vec<PathBuf> {
    Vec::new()
}

pub(crate) fn user_services() -> super::UserServices {
    super::UserServices::Absent
}

pub fn service_files(_: &Path, _: Option<PathBuf>, _: &str) -> Vec<(PathBuf, String)> {
    Vec::new()
}

pub fn services(_: &[u32]) -> Services {
    HashMap::new()
}

pub fn memory() -> Memory {
    Memory::default()
}

pub fn mounts() -> HashSet<PathBuf> {
    HashSet::new()
}

pub fn in_memory(_: &Path) -> bool {
    false
}

pub fn data_dir(env: &dyn Fn(&str) -> Option<String>) -> Option<PathBuf> {
    super::procfs::xdg_data_dir(env)
}

pub fn has_network_route() -> Option<bool> {
    None
}

pub(crate) mod groups {
    use anyhow::{Result, bail};

    use crate::platform::{GroupLimits, SliceMemory};

    const NONE: &str = "this system has no limits for groups of processes";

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

pub fn open_to_owner(_: BorrowedFd<'_>, _: &CStr, _: u32) -> std::io::Result<()> {
    Err(std::io::ErrorKind::PermissionDenied.into())
}

pub fn listener(_: u16) -> Option<u32> {
    None
}

pub fn power() -> Option<super::Power> {
    None
}
