//! What the tests that run the built binary share.

use std::io::Write as _;
use std::os::unix::process::CommandExt as _;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::Mutex;

/// The listening socket of a hub a test starts, bound here and handed over as a restarting hub
/// hands its own to its successor (#789). A port chosen and released before the hub binds it can
/// be taken meanwhile, by a test running beside this one (scripts/ci-test.sh).
pub struct HubSocket {
    pub addr: String,
    socket: std::net::TcpListener,
}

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

/// Ends what a test names, once the test is done with it or its program is gone, however it
/// ended: also by `SIGKILL`, where no `drop` runs (#1901, #2395). An `sh` reads a pipe that only
/// this program holds, so the pipe ends when the program does, and dropping this closes it too.
/// It ends each process named, if the number is still the one that started when it was named,
/// then runs each `dev down --release` named, then ends each tmux server by its socket, then
/// removes each folder.
#[allow(dead_code)] // Not every test binary names every kind.
pub struct Watch {
    sh: Option<Child>,
    /// Waited for once the watcher has ended them, so that none stays a zombie.
    kept: Mutex<Vec<Child>>,
}

const WATCH: &str = r#"
# Unquoted, to squeeze the spaces: compared with a value `read` has trimmed.
born() { echo $(ps -o lstart= -p "$1" 2>/dev/null); }
pids= devs= servers= folders= nl='
'
tab=$(printf '\t')
while IFS=' ' read -r what value; do
  case $what in
    process) b=$(born "$value"); [ -n "$b" ] && pids="$pids$value $b$nl" ;;
    dev) case "$nl$devs" in *"$nl$value$nl"*) ;; *) devs="$devs$value$nl" ;; esac ;;
    tmux) servers="$servers$value$nl" ;;
    folder) folders="$folders$value$nl" ;;
    end) break ;;
  esac
done
killed=
while read -r pid b; do
  [ -n "$pid" ] && [ "$(born "$pid")" = "$b" ] && kill -KILL "$pid" && killed="$killed $pid"
done <<EOF
$pids
EOF
# Until they are gone, or unreaped by a test that still runs: a folder is removed next.
for pid in $killed; do
  n=0
  while [ "$n" -lt 100 ]; do
    case $(ps -o stat= -p "$pid") in '' | Z*) break ;; esac
    n=$((n + 1)); sleep 0.05
  done
done
# A test's own `dev down`, for what `dev up` started and the test has no number of. Only while
# the repository, its HOME and its data dir are all there, each given outright: with one gone,
# `dev` could fall back to a person's own fleet.
while IFS=$tab read -r exe repo home; do
  [ -n "$exe" ] && [ -d "$repo" ] && [ -d "$home" ] && [ -d "$home/data" ] || continue
  (
    cd "$repo" || exit
    unset AGENT_FLEET_INSTANCE
    HOME="$home" AGENT_FLEET_HOME="$home/data" AGENT_FLEET_DEV_SHARED="$home/shared" \
      "$exe" dev down --release </dev/null
  )
done <<EOF
$devs
EOF
# A tmux server one of them was starting may not listen yet.
[ -n "$killed" ] && [ -n "$servers" ] && sleep 1
# By the socket's whole path: with `-L`, tmux goes to `/tmp` when the folder is gone, and would
# end the server of a person's own fleet.
while IFS= read -r socket; do
  [ -n "$socket" ] && tmux -S "$socket" kill-server
done <<EOF
$servers
EOF
cd / || exit
while IFS= read -r folder; do
  [ -n "$folder" ] && rm -rf -- "$folder"
done <<EOF
$folders
EOF
"#;

#[allow(dead_code)]
impl Watch {
    /// A group of its own: what stops the test's whole group leaves the watcher to work.
    pub fn new() -> Self {
        let sh = Command::new("sh")
            .args(["-c", WATCH, "watch"])
            .process_group(0)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        Self {
            sh: Some(sh),
            kept: Mutex::default(),
        }
    }

    /// A child of this program that it has not waited for, so that the number is still its own.
    pub fn process(&self, pid: u32) {
        self.say("process", &pid.to_string());
    }

    /// A child the test has no further use for: named, and reaped when this is dropped.
    pub fn keep(&self, child: Child) {
        self.process(child.id());
        self.kept.lock().unwrap().push(child);
    }

    /// A repository of this test's own where it runs `dev up`: `exe dev down --release` is run
    /// there, with `home` as HOME and `home/data` as the data dir.
    pub fn dev(&self, exe: &Path, repo: &Path, home: &Path) {
        let all = [exe, repo, home].map(|p| p.to_str().unwrap()).join("\t");
        self.say("dev", &all);
    }

    /// The server of the socket at this whole path, whether it runs yet or not.
    pub fn tmux(&self, socket: &Path) {
        self.say("tmux", socket.to_str().unwrap());
    }

    /// A folder of this test's own.
    pub fn folder(&self, folder: &Path) {
        self.say("folder", folder.to_str().unwrap());
    }

    fn say(&self, what: &str, value: &str) {
        let mut pipe = self.sh.as_ref().and_then(|sh| sh.stdin.as_ref()).unwrap();
        writeln!(pipe, "{what} {value}").unwrap();
    }
}

impl Drop for Watch {
    /// The same end a stopped run gets, the cleaning of the watcher. It is told so, not left to
    /// the end of the pipe: on a Mac a child that another test starts at the wrong moment holds
    /// the pipe too, for as long as it runs.
    fn drop(&mut self) {
        if let Some(mut sh) = self.sh.take() {
            if let Some(mut pipe) = sh.stdin.take() {
                let _ = writeln!(pipe, "end");
            }
            let _ = sh.wait();
        }
        for child in self.kept.get_mut().into_iter().flatten() {
            let _ = child.wait();
        }
    }
}

/// Whether something answers an HTTP request at `addr`.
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
