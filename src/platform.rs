//! What the fleet asks the operating system, answered per platform in `src/platform/<name>.rs`:
//! one is compiled in. All answer the same questions, so a new platform does not compile until
//! each has an answer, "this cannot be told here" included. No other module's rule is known here.
//!
//! What the files of `/proc` and the output of the BSD tools say is read in `platform/procfs.rs`
//! and `platform/tools.rs`, whose tests run on every platform.

use std::collections::HashMap;

use chrono::{DateTime, Utc};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "macos")]
mod macos;
#[cfg(not(any(target_os = "linux", target_os = "macos")))]
mod other;
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub(crate) mod procfs;
#[cfg_attr(target_os = "linux", allow(dead_code))]
pub(crate) mod tools;

#[cfg(target_os = "linux")]
use linux as os;
#[cfg(target_os = "macos")]
use macos as os;
#[cfg(not(any(target_os = "linux", target_os = "macos")))]
use other as os;

#[derive(Debug, Clone, PartialEq, Default)]
pub struct Proc {
    pub ppid: u32,
    /// CPU time so far, reaped children included.
    pub cpu_ms: u64,
    pub rss_kb: u64,
    pub name: String,
    /// `None` when unreadable; a deleted directory keeps its old path and `deleted`.
    pub cwd: Option<String>,
    pub deleted: bool,
    /// The argv as one line, when the platform reports it.
    pub args: Option<String>,
    /// When the process started, when the platform reports it.
    pub started: Option<DateTime<Utc>>,
    /// The start's boot identity (Linux only): boot id and start ticks, which a wall-clock
    /// step cannot move.
    pub start: Option<BootStart>,
    /// The process-group id — the group leader's pid — when the platform reports it.
    pub pgid: Option<u32>,
    /// The session id (Linux `/proc/<pid>/stat`, readable even under `PR_SET_DUMPABLE=0`);
    /// macOS `ps` reports none (#470).
    pub sid: Option<u32>,
    /// STAT Z: exited, waiting for its parent to reap it.
    pub zombie: bool,
    /// The service manager unit that owns it (a systemd `*.service`, a launchd label):
    /// intentional, never an orphan.
    pub service: Option<String>,
}

/// A process attempt's identity that a wall-clock step cannot move: the boot it ran in and
/// its start in clock ticks since that boot. A Linux `started` is `btime + ticks`, and a
/// step (chrony, VM pause) moves `btime`, so `started` alone can name the same process twice.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct BootStart {
    pub boot_id: String,
    pub ticks: u64,
}

/// What one cheap look at a process says.
#[derive(Debug, PartialEq)]
pub(crate) struct Glance {
    pub name: String,
    pub zombie: bool,
    pub ppid: u32,
}

/// The machine's memory in bytes; a counter the platform cannot read is zero.
#[derive(Debug, Default, Clone, Copy, PartialEq)]
pub(crate) struct Memory {
    pub used: u64,
    pub total: u64,
    pub swap_used: u64,
    pub swap_total: u64,
}

/// What is so on a platform, whatever machine it is.
pub(crate) struct Facts {
    /// `expr` by its full path.
    pub expr: &'static str,
    /// What opens a page in the person's browser.
    pub opener: &'static str,
    /// The user's cache folder, under the home directory.
    pub caches: &'static str,
    /// Every path `/tmp` may go by.
    pub tmp: &'static [&'static str],
    /// Whether `$TMPDIR` is a folder that other apps keep files in for days (macOS's
    /// `/var/folders/.../T`), so its old files are no leftovers.
    pub tmpdir_is_apps: bool,
    /// Whether Apple's simulators and devices can be attached (`xcrun`).
    pub apple_devices: bool,
    /// Whether the service manager stops a service's whole cgroup, so what must outlive the
    /// host needs a scope of its own. Else a process group of its own is enough (launchd).
    pub service_stops_all: bool,
    /// Whether cargo leaves each codegen unit's debug info in `target/` for good (#303).
    pub unpacked_debuginfo: bool,
    /// Whether a host takes only a commit CI published a build of (#1751): CI publishes once
    /// every check is green, the macOS one too, so no Mac runs code no Mac has tested.
    pub published_only: bool,
    /// The bytes in one unit of `getrusage`'s peak memory.
    pub maxrss_unit: u64,
}

pub(crate) const FACTS: Facts = os::FACTS;

/// Every process on this machine at one moment. Empty where it cannot be read.
pub(crate) use os::processes;

/// When `pid` started, to the second, as `processes` says it; and as closely as the system
/// tells.
pub(crate) use os::{started, started_exact};

/// `pid`'s start as a stepped clock leaves it alone.
pub(crate) use os::boot_start;

/// One look at `pid`, for the price of a small file: `None` also where there is no such file.
pub(crate) use os::glance;

/// `pid`'s argv; empty when it is gone.
pub(crate) use os::argv;

/// The argv of each of `pids`, all read at one moment where one read per pid would be slow. A
/// pid that is gone is left out, or has an empty argv.
pub(crate) use os::argvs;

/// `pid`'s working directory.
pub(crate) use os::cwd;
pub(crate) use os::terminal_input;

/// `pid`'s environment, NUL-separated.
pub(crate) use os::environ;

/// `pid`'s program file and whether the kernel says it is deleted; `None` when it cannot be
/// read, and on macOS, which reports neither.
pub(crate) use os::program_file;

/// The program file of every process whose file can be read.
pub(crate) use os::program_files;

/// The service manager's unit of each of `pids` that has one. The unit this process itself runs
/// in never counts: a leftover reparented into the host's own service must stay provable.
pub(crate) use os::services;

/// The service files a person may have written for the hub or the host (`role`), as the guide
/// has them, and the command that starts the one of each. `config` is `$XDG_CONFIG_HOME`.
pub(crate) use os::service_files;

pub(crate) use os::memory;

/// Every mount point on this machine but `/`, from the table the kernel keeps, without asking a
/// filesystem anything; empty if it cannot be read.
pub(crate) use os::mounts;

/// Whether `path` is on a filesystem in memory.
pub(crate) use os::in_memory;

/// The fleet's data folder as a process with this environment spells it. A relative path in it
/// proves nothing.
pub(crate) use os::data_dir;

pub(crate) type Services = HashMap<u32, String>;
