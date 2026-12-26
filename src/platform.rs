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
    /// Where a shell writes how early the kernel is to take it when memory runs out, as that
    /// shell names the file; what it starts inherits the number. `None`: no such thing here.
    pub oom_score: Option<&'static str>,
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

/// Whether swap that is nearly full says the machine is short of memory: no where the system
/// makes swap as it needs it, so that it always looks nearly full.
pub(crate) use os::full_swap_is_a_shortage;

/// Whether the system itself says right now that memory is short. No where it says no such
/// thing, or cannot be asked.
pub(crate) use os::memory_pressed;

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

pub(crate) use os::memory;

/// Gives `owner`'s rights on the folder `name` in the open folder `parent` back to it, also when
/// it has none. Never through a link, and only on a folder `owner` owns.
pub(crate) use os::open_to_owner;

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
