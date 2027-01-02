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
    /// on macOS by `getsid` (#470).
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

/// What a slice of agents' commands says of its memory, each file's text as it is.
pub(crate) struct SliceMemory {
    /// `memory.events` and `memory.events.local`.
    pub events: String,
    pub local: String,
    /// Its `memory.max`, and that of the group of all agents.
    pub max: String,
    pub all_max: String,
}

/// What one group of processes may hold (`groups`, #2216). `None`: not limited.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct GroupLimits {
    /// Bytes of memory, past which the kernel ends a process of the group.
    pub memory: u64,
    pub swap: Option<u64>,
    /// Processes and threads, past which none more starts.
    pub tasks: Option<u64>,
}

/// Groups of processes the system limits, named as the system names them.
pub(crate) use os::groups;

/// What is so on a platform, whatever machine it is.
pub(crate) struct Facts {
    /// `expr` by its full path.
    pub expr: &'static str,
    /// What opens a page in the person's browser.
    pub opener: &'static str,
    /// The user's cache folder, under the home directory.
    pub caches: &'static str,
    /// Caches under the home directory that the disk floor may delete whole (#2473): each tool
    /// fetches or builds its own again with no command run for it. Not browsers, models or
    /// anything a person installs by hand.
    pub tool_caches: &'static [(&'static str, Held)],
    /// The longest path a Unix socket may have, in bytes: `sun_path` less its closing zero.
    pub socket_path_max: usize,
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
    /// The name of this machine's program on a release, when one is published for it (#2374).
    pub download: Option<&'static str>,
    /// Where a shell writes how early the kernel is to take it when memory runs out, as that
    /// shell names the file; what it starts inherits the number. `None`: no such thing here.
    pub oom_score: Option<&'static str>,
    /// The bytes in one unit of `getrusage`'s peak memory.
    pub maxrss_unit: u64,
    /// The line that puts a pane's shell, and all it then starts, in the class of
    /// [`lower_command`] (#2367). `None`: no such thing here.
    pub lower_shell: Option<&'static str>,
    /// Whether that line replaces the shell with a new one, which must be awaited.
    pub lower_replaces_shell: bool,
    /// What a shell runs to say `low` when it is in that class. `{exe}` stands for this
    /// program's full path, quoted.
    pub lower_check: &'static str,
}

pub(crate) const FACTS: Facts = os::FACTS;

/// What keeps a tool cache in place while it runs, for a cache where "nothing has a file of it
/// open" proves too little.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
// Only a Mac's `FACTS` names a cache.
#[allow(dead_code)]
pub(crate) enum Held {
    /// Only an open file.
    OpenFile,
    /// An Xcode build too: it opens its module cache's files for a moment each.
    Build,
    /// A booted simulator too, which runs from its caches, or an Xcode build.
    BootedOrBuild,
}

/// What of Apple's tools runs now.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct Apple {
    pub booted: bool,
    pub building: bool,
}

/// [`Apple`] as `table` (`processes`) says it; `None` when it cannot be told, which an empty
/// table means. A name counts in any word of a command line, as a path with a space in it is
/// cut there: a false match only leaves a cache where it is.
pub(crate) fn apple_running(table: &std::collections::HashMap<u32, Proc>) -> Option<Apple> {
    let runs = |names: &[&str]| {
        table.values().any(|p| {
            names.contains(&p.name.as_str())
                || p.args.as_deref().is_some_and(|a| {
                    a.split_whitespace()
                        .any(|w| names.contains(&w.rsplit('/').next().unwrap_or(w)))
                })
        })
    };
    (!table.is_empty()).then(|| Apple {
        // One per booted device.
        booted: runs(&["launchd_sim"]),
        // The IDE and its build services stay up between builds: they count all the same.
        building: runs(&["xcodebuild", "XCBBuildService", "SWBBuildService", "Xcode"]),
    })
}

/// The user who holds the TCP connection from `peer` to `local`, both ends on this machine;
/// `None` when this system does not say, or has no such connection.
pub(crate) use os::peer_user;

/// Every process on this machine at one moment. Empty where it cannot be read.
pub(crate) use os::processes;

/// The process group in the foreground of the terminal that controls `pid`; `None` where `pid`
/// has no terminal or cannot be read.
pub(crate) use os::terminal_front;

/// When `pid` started, to the second, as `processes` says it; and as closely as the system
/// tells.
pub(crate) use os::{started, started_exact};

/// When `pid` started, on the clock as it reads now and fine enough to set beside a file's
/// time: `started_exact` may be a second early where the boot time is kept in whole seconds.
/// `None` also when the system's clocks could not be read close enough together.
pub(crate) use os::started_beside_files;

/// When the computer came up, to the second.
pub(crate) use os::booted_at;

/// `pid`'s start as a stepped clock leaves it alone.
pub(crate) use os::boot_start;

/// Whether swap that is nearly full says the machine is short of memory: no where the system
/// makes swap as it needs it, so that it always looks nearly full.
pub(crate) use os::full_swap_is_a_shortage;

/// Whether the system itself says right now that memory is short. No where it says no such
/// thing, or cannot be asked.
pub(crate) use os::memory_pressed;

/// What the system itself says of its memory, as it says it. Asked by the machine watch alone:
/// the heavy queue admits by `memory_pressed`, which stays as it is.
// Each system makes one of the last two.
#[allow(dead_code)]
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum MemoryWord {
    /// It says nothing, or could not be asked.
    Silent,
    /// macOS' pressure level: 1 normal, 2 warning, 4 critical.
    Level(u32),
    /// Linux: the percent of the last minute in which something waited for memory.
    Waiting(f64),
}
pub(crate) use os::memory_word;

/// The memory `pid` holds, what of it is swapped too. `None` where that cannot be read, as of
/// another user's process on macOS.
pub(crate) use os::memory_held;

/// The name of the program in `pid` where the process table's own is cut at a space or names a
/// part of an app; `None` where the table's is the one to say.
pub(crate) use os::program_name;

/// The battery of a machine that has one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Power {
    pub on_battery: bool,
    pub percent: u8,
}

/// `None`: no battery, or the system does not say. Both read as on AC.
pub(crate) use os::power;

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
pub(crate) use os::terminal_of;

/// `pid`'s environment, NUL-separated.
pub(crate) use os::environ;

/// Whether this system can hide the environment of its own programs, so that an empty one may be
/// one it held back (#3083). A Mac does with System Integrity Protection on.
pub(crate) use os::hides_environments;

/// Whether `pid` has a controlling terminal; `None` where that cannot be told.
pub(crate) use os::has_terminal;
/// The same, told on Linux too, where `has_terminal` is not asked.
pub(crate) use os::on_terminal;

/// Every process the service manager started, whatever it is called; `None` when any of them
/// may be missing.
pub(crate) use os::service_pids;

/// The user `pid` runs as; `None` when it cannot be told, and everywhere but Linux.
pub(crate) use os::owner;

/// A unix socket a process listens on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Listening {
    /// As it was bound, also once the file is gone.
    pub path: String,
    /// The other sockets of that path: each connection to it, taken or still waiting.
    pub connected: usize,
}

/// Who listens on a TCP port of this machine.
pub(crate) use os::listener;
/// The unix sockets `pid` listens on, as the kernel says; `None` where it does not say.
pub(crate) use os::listening;
/// Which mount namespace `pid` is in; `None` where that cannot be told. Two with the same text
/// see one file system.
pub(crate) use os::mount_namespace;

/// `pid`'s program file and whether the kernel says it is deleted; `None` when it cannot be
/// read, and on macOS, which reports neither.
pub(crate) use os::program_file;

/// The path of `pid`'s executable, links resolved; `None` when it cannot be read. Unlike
/// `program_file` it answers on macOS too, and says nothing about deletion. There it is `None`
/// once the file is deleted; Linux still tells the path it had.
pub(crate) use os::program_path;

/// The program file of every process whose file can be read.
pub(crate) use os::program_files;

/// The service manager's unit of each of `pids` that has one. The unit this process itself runs
/// in never counts: a leftover reparented into the host's own service must stay provable.
pub(crate) use os::services;

/// The service files a person may have written for the hub or the host (`role`), as the guide
/// has them, and the command that starts the one of each. `config` is `$XDG_CONFIG_HOME`.
pub(crate) use os::service_files;

/// Whether `setup` makes services of the user on this platform, and can here.
#[derive(Debug, Clone, Copy, PartialEq)]
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub(crate) enum UserServices {
    Here,
    /// This platform has them, and `setup` does not make them yet.
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    NotYet,
    /// The system runs no service manager, as in a container.
    Absent,
    /// It runs one, and this user's does not answer.
    NoManager,
}
pub(crate) use os::user_services;

pub(crate) use os::memory;

/// A command for `program` that runs, with all it starts, in a class below the person's own
/// programs: the agents' work must not freeze their windows (#2367). Lower, never stopped.
pub(crate) use os::lower_command;

/// The priority of `pid` that the processor time it used does not move (#2481). macOS only:
/// `None` elsewhere, and where it cannot be read.
pub(crate) use os::base_priority;

/// The answer of `lower-check`: a clamped program stands at a base priority of 20 or less, an
/// unclamped shell at 31. One that cannot be read is never `low`.
pub(crate) fn lower_answer(base: Option<i32>) -> &'static str {
    match base {
        Some(..=20) => "low",
        Some(_) => "not low",
        None => "cannot read",
    }
}

/// [`lower_command`] where `lower`, else `program` as it is.
pub(crate) fn class_command(program: &std::ffi::OsStr, lower: bool) -> std::process::Command {
    match lower {
        true => lower_command(program),
        false => std::process::Command::new(program),
    }
}

/// A shell cannot clamp itself, so macOS replaces it by itself under `taskpolicy`, by the same
/// pid. The same shell is run under it first: an `exec` that fails can end the shell and its
/// pane. The exported environment stays; the rc files run again.
#[cfg(any(target_os = "macos", test))]
pub(crate) const REPLACE_SHELL: &str = "s=$(ps -o comm= -p $$) && s=${s#-} && \
    /usr/sbin/taskpolicy -c utility \"$s\" -c : >/dev/null 2>&1 && \
    exec /usr/sbin/taskpolicy -c utility \"$s\" -i";

/// Gives `owner`'s rights on the folder `name` in the open folder `parent` back to it, also when
/// it has none. Never through a link, and only on a folder `owner` owns.
pub(crate) use os::open_to_owner;

/// The id of the mount the open folder `fd` is on, which tells a bind mount of the same disk
/// apart; `None` where the system does not say.
pub(crate) use os::mount_id;

/// Every mount point on this machine but `/`, from the table the kernel keeps, without asking a
/// filesystem anything; empty if it cannot be read.
pub(crate) use os::mounts;

/// Whether `path` is on a filesystem in memory.
pub(crate) use os::in_memory;

/// Whether removing a file under a path frees the blocks it is counted with: false where a
/// filesystem lets two files share them without a hard link, a clone or a reflink (#2102).
pub(crate) use os::frees_its_blocks;

/// The fleet's data folder as a process with this environment spells it. A relative path in it
/// proves nothing.
pub(crate) use os::data_dir;

/// Whether this host has an up non-loopback default route (#2351); `None` when it cannot be read.
pub(crate) use os::has_network_route;

/// How an `io::Error` from a network call relates to host connectivity (#2351).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum NetError {
    /// The host itself has no route or the resolver returned a temporary failure.
    NoNetwork,
    /// Name resolution failed (e.g. Linux `Name or service not known`, macOS `nodename nor
    /// servname provided, or not known`, which macOS also returns when offline).
    DnsLookup,
    /// Target-specific failure (e.g. `ConnectionRefused`).
    Other,
}

/// Classifies an `io::Error` from a network probe across Linux and macOS resolver texts (#2351).
pub(crate) fn classify_net_error(io: &std::io::Error) -> NetError {
    if matches!(
        io.kind(),
        std::io::ErrorKind::NetworkUnreachable | std::io::ErrorKind::NetworkDown
    ) {
        return NetError::NoNetwork;
    }
    let msg = io.to_string().to_ascii_lowercase();
    if msg.contains("temporary failure in name resolution")
        || msg.contains("network is unreachable")
        || msg.contains("network is down")
    {
        return NetError::NoNetwork;
    }
    if msg.contains("failed to lookup address information")
        || msg.contains("name or service not known")
        || msg.contains("nodename nor servname provided, or not known")
        || msg.contains("no address associated with hostname")
    {
        return NetError::DnsLookup;
    }
    NetError::Other
}

pub(crate) type Services = HashMap<u32, String>;

#[cfg(test)]
mod lower_answer_tests {
    use super::lower_answer;

    #[test]
    fn a_priority_that_cannot_be_read_is_never_low() {
        assert_eq!(lower_answer(Some(20)), "low");
        assert_eq!(lower_answer(Some(4)), "low");
        assert_eq!(lower_answer(Some(31)), "not low");
        assert_eq!(lower_answer(None), "cannot read");
    }
}

#[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
mod lower_tests {
    use std::process::{Command, Stdio};

    /// What a shell and its grandchild say their class is: the priority on macOS, where a clamp
    /// lowers it, the niceness elsewhere.
    fn class() -> &'static str {
        if cfg!(target_os = "macos") {
            "ps -o pri= -p $$"
        } else {
            "nice"
        }
    }

    #[track_caller]
    fn assert_lower(said: &str) {
        let got: Vec<i32> = said.lines().filter_map(|l| l.trim().parse().ok()).collect();
        assert_eq!(got.len(), 2, "{said:?}");
        for n in got {
            if cfg!(target_os = "macos") {
                assert!(
                    n <= 20,
                    "priority {n} of {said:?}: an unclamped shell has 31"
                );
            } else {
                assert!(n >= 10, "niceness {n} of {said:?}");
            }
        }
    }

    #[test]
    fn a_lowered_command_and_its_grandchild_run_below() {
        let probe = class();
        let grandchild = format!("{probe}; true");
        let script = format!("{probe}; sh -c '{grandchild}'");
        let out = super::lower_command("sh".as_ref())
            .args(["-c", &script])
            .output()
            .unwrap();
        assert_lower(&String::from_utf8_lossy(&out.stdout));
    }

    /// The pane's line in a real shell, which reads the rest of its input as the new shell does.
    #[test]
    fn the_panes_line_lowers_the_shell_and_what_it_starts() {
        let line = super::FACTS.lower_shell.unwrap();
        let probe = class();
        let script = format!("{line}\n{probe}\nsh -c '{probe}; true'\n");
        let home = tempfile::tempdir().unwrap();
        let mut sh = Command::new("sh")
            .env("HOME", home.path())
            .env_remove("ENV")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        std::io::Write::write_all(&mut sh.stdin.take().unwrap(), script.as_bytes()).unwrap();
        let out = sh.wait_with_output().unwrap();
        assert_lower(&String::from_utf8_lossy(&out.stdout));
    }

    /// The Mac's line with a stand-in for `taskpolicy`: with none, or one that may not run,
    /// the shell lives and reads on; with a working one it is replaced and reads on.
    #[test]
    fn the_replacing_line_never_ends_the_shell() {
        let dir = tempfile::tempdir().unwrap();
        let tool = dir.path().join("taskpolicy");
        let ran = |text: Option<&str>| {
            if let Some(text) = text {
                crate::write_script(&tool, text);
            }
            let line =
                super::REPLACE_SHELL.replace("/usr/sbin/taskpolicy", &tool.to_string_lossy());
            let script = format!("{line}\necho \"alive ${{CLAMPED:-no}}\"\n");
            // bash, as a pane's: dash reads a piped script whole, and its successor gets none.
            let mut sh = Command::new("bash")
                .env("HOME", dir.path())
                .env_remove("ENV")
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .spawn()
                .unwrap();
            std::io::Write::write_all(&mut sh.stdin.take().unwrap(), script.as_bytes()).unwrap();
            String::from_utf8_lossy(&sh.wait_with_output().unwrap().stdout).into_owned()
        };
        assert_eq!(ran(None), "alive no\n", "no tool");
        let refuses = "#!/bin/sh\nexit 1\n";
        assert_eq!(ran(Some(refuses)), "alive no\n", "a tool that may not run");
        let works = "#!/bin/sh\nshift 2\nCLAMPED=yes exec \"$@\"\n";
        assert_eq!(ran(Some(works)), "alive yes\n");
    }

    #[test]
    fn a_lowered_program_that_is_not_there_fails_as_before() {
        let missing = super::lower_command("agent-fleet-no-such-program".as_ref()).status();
        assert_eq!(missing.unwrap_err().kind(), std::io::ErrorKind::NotFound);
    }
}

/// A pseudo-terminal for tests of `terminal_input`, here and in the sweep's.
#[cfg(test)]
pub(crate) mod pty {
    use std::ffi::CStr;
    use std::fs::{File, FileTimes};
    use std::io::Write;
    use std::os::fd::{FromRawFd, OwnedFd};
    use std::os::unix::fs::OpenOptionsExt;
    use std::path::PathBuf;
    use std::time::{Duration, SystemTime, UNIX_EPOCH};

    pub(crate) struct Pty {
        /// What is written here is typed into the terminal.
        master: File,
        pub(crate) path: PathBuf,
    }

    impl Pty {
        pub(crate) fn open() -> Pty {
            // SAFETY: the descriptor is checked and then owned; `ptsname`'s answer is copied
            // at once, and the lock keeps two tests from sharing its buffer.
            static NAMES: std::sync::Mutex<()> = std::sync::Mutex::new(());
            let _one = NAMES.lock().unwrap_or_else(|e| e.into_inner());
            unsafe {
                let fd = libc::posix_openpt(libc::O_RDWR | libc::O_NOCTTY);
                assert!(fd >= 0, "posix_openpt");
                // Held by the test alone: a shell that inherited it would never see its
                // terminal end, and would outlive the test (#2429).
                assert_eq!(libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC), 0, "fcntl");
                let master = File::from(OwnedFd::from_raw_fd(fd));
                assert_eq!(libc::grantpt(fd), 0, "grantpt");
                assert_eq!(libc::unlockpt(fd), 0, "unlockpt");
                let name = libc::ptsname(fd);
                assert!(!name.is_null(), "ptsname");
                let path = PathBuf::from(CStr::from_ptr(name).to_string_lossy().into_owned());
                Pty { master, path }
            }
        }

        /// The terminal's side a program has as its stdin.
        pub(crate) fn side(&self) -> File {
            std::fs::OpenOptions::new()
                .read(true)
                .write(true)
                .custom_flags(libc::O_NOCTTY)
                .open(&self.path)
                .unwrap()
        }

        /// Sets when the terminal was last read from, once no program is about to move it:
        /// macOS stamps it when a `read` starts, before anything is typed (#1946), so a
        /// program the test just started could put it back to now. Set again until it has
        /// stayed for half a second.
        pub(crate) fn read_at(&self, at: SystemTime) {
            let accessed = || std::fs::metadata(&self.path).unwrap().accessed().unwrap();
            let secs = |t: SystemTime| t.duration_since(UNIX_EPOCH).unwrap().as_secs();
            let stays = || {
                (0..50).all(|_| {
                    std::thread::sleep(Duration::from_millis(10));
                    secs(accessed()) == secs(at)
                })
            };
            let set = (0..20).any(|_| {
                let times = FileTimes::new().set_accessed(at);
                self.side().set_times(times).unwrap();
                stays()
            });
            assert!(set, "something keeps reading the test's terminal");
        }

        /// What the terminal shows, as it comes.
        pub(crate) fn output(&self) -> File {
            self.master.try_clone().unwrap()
        }

        pub(crate) fn type_in(&mut self, text: &str) {
            self.master.write_all(text.as_bytes()).unwrap();
        }
    }
}

/// A program of a test's own, running at a path the test chose.
#[cfg(test)]
pub(crate) mod running {
    use std::path::Path;
    use std::process::{Child, Command, Stdio};

    const SLEEP: &str = "AGENT_FLEET_TEST_SLEEP";

    /// What the copy `Running::copy` starts runs.
    #[test]
    #[ignore = "only the copy another test starts"]
    fn sleeper() {
        if std::env::var_os(SLEEP).is_some() {
            std::thread::sleep(std::time::Duration::from_secs(60));
        }
    }

    pub(crate) struct Running(pub(crate) Child);

    impl Running {
        /// Copies this test binary to `at` and runs it with `env` besides the usual. By `cp`,
        /// so no thread here holds the file open for writing when it is run; and not a
        /// system program, whose copy macOS kills. Returns once its environment can be read:
        /// `spawn` returns when the exec is under way, and for a moment after it is empty.
        pub(crate) fn copy(at: &Path, env: &[(&str, &str)]) -> Running {
            let me = std::env::current_exe().unwrap();
            let ok = Command::new("cp").args([me.as_path(), at]).status();
            assert!(ok.unwrap().success());
            let child = Command::new(at)
                .args(["--exact", "platform::running::sleeper", "--ignored"])
                .env(SLEEP, "1")
                .envs(env.iter().copied())
                .stdout(Stdio::null())
                .spawn()
                .unwrap();
            let running = Running(child);
            let mark = format!("{SLEEP}=1");
            let by = std::time::Instant::now() + std::time::Duration::from_secs(10);
            while !super::environ(running.0.id())
                .is_some_and(|e| e.split(|&b| b == 0).any(|v| v == mark.as_bytes()))
            {
                assert!(
                    std::time::Instant::now() < by,
                    "Running::copy: {}'s environment is not readable",
                    at.display()
                );
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
            running
        }
    }

    impl Drop for Running {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    /// An updater may remove an old version while a program still runs it.
    #[test]
    fn a_programs_path_is_told_also_after_its_file_was_deleted() {
        let dir = tempfile::tempdir().unwrap();
        let at = std::fs::canonicalize(dir.path()).unwrap().join("program");
        let program = Running::copy(&at, &[]);
        let before = super::program_path(program.0.id());
        std::fs::remove_file(&at).unwrap();
        let after = super::program_path(program.0.id());
        assert_eq!(before.as_deref(), Some(at.as_path()));
        // macOS cannot name a deleted file, so such a program is told nothing about there.
        let kept = (!cfg!(target_os = "macos")).then_some(at.as_path());
        assert_eq!(after.as_deref(), kept);
    }
}

#[cfg(test)]
mod power_tests {
    use super::*;

    #[test]
    fn pmset_says_the_charge_and_the_source() {
        let pmset = |source: &str, battery: &str| {
            format!(
                "Now drawing from '{source} Power'\n -InternalBattery-0 (id=4587619)\t{battery} \
                 present: true\n"
            )
        };
        let read = |s: String| tools::parse_pmset(&s).map(|p| (p.on_battery, p.percent));
        let discharging = pmset("Battery", "19%; discharging; 0:40 remaining");
        assert_eq!(read(discharging), Some((true, 19)));
        let unknown = pmset("Battery", "55%; discharging; (no estimate)");
        assert_eq!(read(unknown), Some((true, 55)));
        let charging = pmset("AC", "71%; charging; 1:02 remaining");
        assert_eq!(read(charging), Some((false, 71)));
        let charged = pmset("AC", "100%; charged; 0:00 remaining");
        assert_eq!(read(charged), Some((false, 100)));
        let held = pmset("AC", "80%; AC attached; not charging");
        assert_eq!(read(held), Some((false, 80)));
        assert_eq!(read("Now drawing from 'AC Power'\n".into()), None);
        assert_eq!(read(String::new()), None);
    }

    #[test]
    fn a_program_that_hangs_says_nothing() {
        let within = std::time::Duration::from_millis(200);
        assert_eq!(tools::output_within("sleep", &["30"], within), None);
        let said = tools::output_within("echo", &["x"], within);
        assert_eq!(said.as_deref(), Some("x\n"));
    }
}

#[cfg(test)]
mod terminal_tests {
    use std::time::{Duration, SystemTime, UNIX_EPOCH};

    fn secs(at: Option<SystemTime>) -> Option<u64> {
        at.map(|t| t.duration_since(UNIX_EPOCH).unwrap().as_secs())
    }

    #[test]
    fn a_terminals_input_time_moves_when_something_is_typed_into_it() {
        let mut pty = super::pty::Pty::open();
        let mut child = std::process::Command::new("sh")
            // It reads again after the input, as a shell does at its next prompt: on macOS
            // that second read is what moves the time (`macos::terminal_input`).
            .args(["-c", "read line; read more; exec sleep 60"])
            .stdin(pty.side())
            .spawn()
            .unwrap();
        let old = SystemTime::now() - Duration::from_secs(3600);
        pty.read_at(old);
        let untouched = super::terminal_input(child.id());
        pty.type_in("git push\n");
        let typed = (0..500).any(|_| {
            std::thread::sleep(Duration::from_millis(10));
            secs(super::terminal_input(child.id())) > secs(Some(old))
        });
        child.kill().unwrap();
        child.wait().unwrap();
        assert_eq!(secs(untouched), secs(Some(old)));
        assert!(typed);
    }

    #[test]
    fn a_process_with_no_terminal_on_its_stdin_has_no_input_time() {
        let mut child = std::process::Command::new("sleep")
            .arg("60")
            .stdin(std::process::Stdio::null())
            .spawn()
            .unwrap();
        let got = super::terminal_input(child.id());
        child.kill().unwrap();
        child.wait().unwrap();
        assert_eq!(got, None);
    }

    #[test]
    fn default_route_parsers_work_for_linux_and_macos() {
        let v4_up = "Iface\tDestination\tGateway\tFlags\tRefCnt\tUse\tMetric\tMask\tMTU\tWindow\tIRTT\n\
                     eth0\t00000000\t0102A8C0\t0003\t0\t0\t100\t00000000\t0\t0\t0\n";
        let v4_only_local = "Iface\tDestination\tGateway\tFlags\tRefCnt\tUse\tMetric\tMask\tMTU\tWindow\tIRTT\n\
                             eth0\t0002A8C0\t00000000\t0001\t0\t0\t100\t00FFFFFF\t0\t0\t0\n";
        let v6_up = "00000000000000000000000000000000 00 00000000000000000000000000000000 00 fe800000000000000000000000000001 00000064 00000001 00000000 00000003 eth0\n";
        assert_eq!(
            super::procfs::has_default_route(Some(v4_up), None),
            Some(true)
        );
        assert_eq!(
            super::procfs::has_default_route(Some(v4_only_local), Some("")),
            Some(false)
        );
        assert_eq!(
            super::procfs::has_default_route(Some(v4_only_local), Some(v6_up)),
            Some(true)
        );
        assert_eq!(super::procfs::has_default_route(None, None), None);

        let bsd_up = "Routing tables\n\nInternet:\nDestination Gateway Flags Netif Expire\n\
                      default 192.168.1.1 UGScg en0\n127 127.0.0.1 UCS lo0\n";
        let bsd_down = "Routing tables\n\nInternet:\nDestination Gateway Flags Netif Expire\n\
                        127 127.0.0.1 UCS lo0\n";
        assert!(super::tools::has_default_route(bsd_up));
        assert!(!super::tools::has_default_route(bsd_down));
    }

    /// #3161: how long programs wait for memory is for the machine watch alone. The heavy queue
    /// admits by `memory_pressed`, which on Linux stays no.
    #[test]
    fn the_waiting_for_memory_is_read_and_holds_no_job_back() {
        let file = "some avg10=0.00 avg60=12.50 avg300=1.00 total=9\n\
                    full avg10=0.00 avg60=3.00 avg300=0.00 total=8\n";
        assert_eq!(super::procfs::parse_waiting(file), Some(12.5));
        assert_eq!(super::procfs::parse_waiting(""), None);
        if let super::MemoryWord::Waiting(_) = super::memory_word() {
            assert!(!super::memory_pressed());
        }
    }

    #[test]
    fn what_a_process_holds_counts_its_swap_and_nothing_it_shares() {
        let status = "Name:\tx\nVmRSS:\t 900 kB\nRssAnon:\t 100 kB\nRssFile:\t 800 kB\n\
                      VmSwap:\t  50 kB\n";
        assert_eq!(super::procfs::parse_held(status), 150 * 1024);
        assert_eq!(super::procfs::parse_held("Name:\tkthreadd\n"), 0);
        // This test itself, on the systems that can say.
        let held = super::memory_held(std::process::id());
        assert!(held.is_none_or(|b| b > 100_000), "{held:?}");
    }

    #[test]
    fn a_program_is_named_by_its_app_or_its_file_and_not_by_a_version() {
        let of = |path: &str| super::tools::name_of_path(path);
        let helper = "/Applications/Big Browser.app/Contents/Frameworks/Helper (Tab).app/\
                      Contents/MacOS/Helper (Tab)";
        assert_eq!(of(helper).as_deref(), Some("Big Browser"));
        assert_eq!(of("/opt/x/bin/node").as_deref(), Some("node"));
        assert_eq!(of("/opt/x/versions/2.1.3"), None);
        assert_eq!(of(""), None);
    }

    #[test]
    fn net_error_classification_covers_linux_and_macos_resolver_texts() {
        use super::{NetError, classify_net_error};
        use std::io::{Error, ErrorKind};

        assert_eq!(
            classify_net_error(&Error::new(ErrorKind::NetworkUnreachable, "no route")),
            NetError::NoNetwork
        );
        assert_eq!(
            classify_net_error(&Error::new(ErrorKind::NetworkDown, "down")),
            NetError::NoNetwork
        );
        assert_eq!(
            classify_net_error(&Error::other(
                "failed to lookup address information: Temporary failure in name resolution"
            )),
            NetError::NoNetwork
        );
        assert_eq!(
            classify_net_error(&Error::other(
                "failed to lookup address information: nodename nor servname provided, or not known"
            )),
            NetError::DnsLookup
        );
        assert_eq!(
            classify_net_error(&Error::other(
                "failed to lookup address information: Name or service not known"
            )),
            NetError::DnsLookup
        );
        assert_eq!(
            classify_net_error(&Error::new(ErrorKind::ConnectionRefused, "refused")),
            NetError::Other
        );
        assert_eq!(
            classify_net_error(&Error::new(ErrorKind::HostUnreachable, "no route to host")),
            NetError::Other
        );
    }
}

/// What the move of the coordinator (#2227) asks the real system.
#[cfg(test)]
mod listen_tests {
    use std::net::TcpListener;

    #[test]
    fn the_listener_of_a_port_is_found_and_a_free_port_has_none() {
        let began = std::time::Instant::now();
        loop {
            let held = TcpListener::bind("127.0.0.1:0").unwrap();
            let port = held.local_addr().unwrap().port();
            let found = super::listener(port);
            drop(held);
            let left = super::listener(port);
            if (found, left) == (Some(std::process::id()), None) {
                break;
            }
            // A program that a parallel test starts holds a copy of the socket for a moment,
            // and the system may give the port to another: again, on a new one (#2927).
            assert!(
                began.elapsed() < std::time::Duration::from_secs(10),
                "port {port}: {found:?} while held, {left:?} once free"
            );
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    }

    /// Not a test: the child the next one reads. The test binary, since macOS shows nobody the
    /// environment of the system's own programs.
    #[test]
    #[ignore = "started by the_environment_of_a_child_shows_its_pane_mark"]
    fn a_child_that_waits() {
        std::thread::sleep(std::time::Duration::from_secs(60));
    }

    #[test]
    fn the_environment_of_a_child_shows_its_pane_mark() {
        let mut child = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "platform::listen_tests::a_child_that_waits",
                "--ignored",
            ])
            .env("TMUX_PANE", "%9")
            .stdout(std::process::Stdio::null())
            .spawn()
            .unwrap();
        // `spawn` can return before the new program's environment is in place.
        let marked = || {
            super::environ(child.id())
                .is_some_and(|env| env.split(|b| *b == 0).any(|e| e == b"TMUX_PANE=%9"))
        };
        let began = std::time::Instant::now();
        let mut seen = marked();
        while !seen && began.elapsed() < std::time::Duration::from_secs(10) {
            std::thread::sleep(std::time::Duration::from_millis(10));
            seen = marked();
        }
        child.kill().unwrap();
        child.wait().unwrap();
        assert!(seen, "its environment shows the mark");
    }
}
