//! Any other Unix: what `ps` and `lsof` say, and nothing else. To support one, copy this file.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use chrono::{DateTime, Utc};

use super::tools::{lsof_cwd, ps_argv, ps_argvs};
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
    oom_score: None,
};

pub fn processes() -> HashMap<u32, Proc> {
    HashMap::new()
}

pub fn started(_: u32) -> Option<DateTime<Utc>> {
    None
}

pub fn started_exact(_: u32) -> Option<DateTime<Utc>> {
    None
}

pub fn memory_pressed() -> bool {
    false
}

pub fn full_swap_is_a_shortage() -> bool {
    true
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
/// No limit groups here.
pub(crate) mod groups {
    use anyhow::{Result, bail};

    use crate::platform::GroupLimits;

    pub(crate) fn unavailable() -> Option<(String, Option<String>)> {
        Some(("this system has no groups the fleet can limit".into(), None))
    }

    pub(crate) fn limit_memory(_group: &str, _bytes: u64) -> Result<()> {
        bail!("this system has no groups the fleet can limit")
    }

    pub(crate) fn limit(_group: &str, _limits: &GroupLimits) -> Result<()> {
        bail!("this system has no groups the fleet can limit")
    }

    pub(crate) fn enter(_pid: u32, _group: &str, _limits: &GroupLimits) -> Result<()> {
        bail!("this system has no groups the fleet can limit")
    }

    pub(crate) fn list(_prefix: &str) -> Result<Vec<String>> {
        Ok(Vec::new())
    }

    pub(crate) fn drop_if_empty(_group: &str) -> Result<Option<u64>> {
        Ok(None)
    }
}
