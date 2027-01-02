//! What the tests that run the built binary share.

use std::ffi::OsStr;
use std::os::unix::process::CommandExt as _;
use std::path::Path;
use std::process::{Child, Command};

mod watch;
#[allow(unused_imports)] // Not every test binary names it.
pub use watch::Watch;

/// `home` as the command's whole home: neither XDG folder is taken over from whoever runs the
/// tests. `AGENT_FLEET_HOME` does not do this alone: the instances of a machine are listed from
/// its platform data folder, so without it a test reads the real ones (#2622).
#[allow(dead_code)] // Not every test binary runs the program this way.
pub trait ClosedHome {
    fn closed_home(&mut self, home: impl AsRef<OsStr>) -> &mut Self;
}

impl ClosedHome for Command {
    fn closed_home(&mut self, home: impl AsRef<OsStr>) -> &mut Self {
        self.env("HOME", home)
            .env_remove("XDG_DATA_HOME")
            .env_remove("XDG_CONFIG_HOME")
    }
}

/// The built program, with nothing on its `PATH` but [`closed_path`].
#[allow(dead_code)] // Not every test binary runs the program.
pub fn agent_fleet() -> Command {
    let mut c = Command::new(env!("CARGO_BIN_EXE_agent-fleet"));
    c.env("PATH", closed_path());
    c
}

/// [`agent_fleet`] with nothing else of the caller's environment.
#[allow(dead_code)] // Not every test binary runs the program.
pub fn agent_fleet_clear() -> Command {
    let mut c = agent_fleet();
    c.env_clear().env("PATH", closed_path());
    c
}

/// The system's tools a test may find. An agent program may be installed beside them, and no
/// test may start a real one: a stand-in comes before them by [`path_without_agents`].
const TOOLS: &str = "awk base64 basename bash cargo cat chmod clear cmp cp curl cut date df diff dirname du \
    echo env expr false find getconf git grep head hostname id kill launchctl ln loginctl ls \
    lsof mkdir mkfifo mktemp mv nice node openssl pgrep pmset printf ps python3 readlink \
    realpath rm rmdir rustc script sed seq setsid sh sleep sort ss stat stty sysctl systemctl \
    systemd-run tail tee timeout tmux touch tr true uname vm_stat wc xargs xcrun";

/// A `PATH` of links to [`TOOLS`] alone, in one folder for all tests of the build.
#[allow(dead_code)] // Not every test binary runs the program.
pub fn closed_path() -> std::ffi::OsString {
    static MADE: std::sync::OnceLock<std::ffi::OsString> = std::sync::OnceLock::new();
    let made = MADE.get_or_init(|| {
        let tools = Path::new(env!("CARGO_TARGET_TMPDIR")).join("tools");
        std::fs::create_dir_all(&tools).unwrap();
        let path = std::env::var_os("PATH").unwrap();
        for tool in TOOLS.split_whitespace() {
            let mut found = std::env::split_paths(&path).map(|d| d.join(tool));
            let Some(file) = found.find(|f| f.is_file()) else {
                continue;
            };
            let link = tools.join(tool);
            if link.exists() {
                continue;
            }
            // Under a name of its own first: the tests of another file may use the folder now, and
            // the rename leaves no moment without the tool.
            let own = tools.join(format!("{tool}.{}", std::process::id()));
            std::os::unix::fs::symlink(file, &own).unwrap();
            std::fs::rename(&own, &link).unwrap();
        }
        tools.into_os_string()
    });
    made.clone()
}

/// [`closed_path`] with `bin` before it, where a test keeps its stand-ins.
#[allow(dead_code)] // Not every test binary has one.
pub fn path_without_agents(bin: &Path) -> std::ffi::OsString {
    let tools = closed_path();
    std::env::join_paths([bin, Path::new(&tools)]).unwrap()
}

/// The listening socket of a hub a test starts, bound here and handed over as a restarting hub
/// hands its own to its successor (#789). A port chosen and released before the hub binds it can
/// be taken meanwhile, by a test running beside this one (scripts/ci-test.sh).
#[allow(dead_code)] // Not every test binary starts a hub.
pub struct HubSocket {
    pub addr: String,
    socket: std::net::TcpListener,
}

#[allow(dead_code)]
impl HubSocket {
    pub fn new() -> Self {
        let socket = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = socket.local_addr().unwrap().to_string();
        Self { addr, socket }
    }

    /// Starts `hub` (`agent-fleet hub`, with `--listen` this address) on the socket, and lets go
    /// of it here: a hub that dies leaves its port refusing, not queueing. `watch` ends it.
    pub fn spawn(self, hub: &mut Command, watch: &Watch) -> Child {
        use std::os::fd::AsRawFd;
        let fd = self.socket.as_raw_fd();
        hub.env("AGENT_FLEET_HUB_FDS", format!("{}={fd}", self.addr));
        // SAFETY: fcntl alone between fork and exec, clearing close-on-exec in this child only.
        unsafe {
            hub.pre_exec(move || {
                if libc::fcntl(fd, libc::F_SETFD, 0) == -1 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
        let mut child = hub.spawn().unwrap();
        watch.process(child.id());
        drop(self.socket);
        // Connecting succeeds before the hub is up: wait for an answer.
        let until = std::time::Instant::now() + std::time::Duration::from_secs(30);
        while !answers(&self.addr) {
            let gone = child.try_wait().unwrap();
            assert!(
                gone.is_none() && std::time::Instant::now() < until,
                "the hub did not start: {gone:?}"
            );
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        child
    }
}

/// Whether something answers an HTTP request at `addr`.
#[allow(dead_code)]
fn answers(addr: &str) -> bool {
    use std::io::{Read as _, Write as _};
    let Ok(mut c) = std::net::TcpStream::connect(addr) else {
        return false;
    };
    let second = Some(std::time::Duration::from_secs(1));
    c.set_read_timeout(second).unwrap();
    write!(
        c,
        "GET / HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\n\r\n"
    )
    .is_ok()
        && c.read(&mut [0; 1]).is_ok_and(|n| n == 1)
}

/// Writes an executable script from a child process: a write descriptor held here would be
/// inherited by a child another test thread forks, and running the script then fails with
/// "Text file busy".
#[allow(dead_code)] // Not every test binary writes one.
pub fn write_script(path: &std::path::Path, body: &str) {
    let ok = std::process::Command::new("sh")
        .args([
            "-c",
            "printf %s \"$1\" > \"$2\" && chmod 755 \"$2\"",
            "sh",
            body,
        ])
        .arg(path)
        .status()
        .unwrap()
        .success();
    assert!(ok, "write {}", path.display());
}

/// Copies a program from a child process, for the same reason as `write_script`.
#[allow(dead_code)] // Not every test binary copies one.
pub fn copy_program(from: &std::path::Path, to: &std::path::Path) {
    let ok = std::process::Command::new("cp")
        .arg(from)
        .arg(to)
        .status()
        .unwrap()
        .success();
    assert!(ok, "copy {}", to.display());
}
