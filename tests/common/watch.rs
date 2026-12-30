//! The watcher of the tests that start a process which outlives them: the one text of it, for
//! the binaries of tests/ (`common`) and for the crate's own tests (`test_watch`).

use std::io::{BufRead as _, BufReader, Write as _};
use std::os::unix::process::CommandExt as _;
use std::path::Path;
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::Mutex;

/// The longest a watcher waits for its test: then it cleans, whether the test ran or not.
const AT_MOST_S: u32 = 3600;

/// Ends what a test names, once the test is done with it or its program is gone, however it
/// ended: also by `SIGKILL`, where no `drop` runs (#1901, #2395). A `bash` reads a pipe that only
/// this program holds, so the pipe ends when the program does, and dropping this closes it too.
/// It ends each process named, if the number is still the one that started when it was named,
/// then runs each `dev down --release` named, then ends each tmux server by its socket, then
/// removes each folder.
///
/// It ends itself whatever happens to the test: when the pipe ends, and at the latest after
/// `AT_MOST_S`, as when some other process still holds the pipe of a test that is gone.
///
/// It is nobody's child: the shell that starts it exits at once. What stops an agent's
/// command ends each process it finds under it by its parent, and so ended a watcher that was
/// the test's child together with the test (#2429).
#[allow(dead_code)] // Not every test binary names every kind.
pub struct Watch {
    /// The watcher's standard input and output.
    sh: Option<(ChildStdin, BufReader<ChildStdout>)>,
    /// Waited for once the watcher has ended them, so that none stays a zombie.
    kept: Mutex<Vec<Child>>,
}

/// Starts `$1` in the background on this shell's standard input, which a shell that is not
/// interactive would otherwise take from a background command, and ends. `bash`, for a `read`
/// that gives up.
const LAUNCH: &str = r#"exec 3<&0; bash -c "$1" watch "$2" <&3 3<&- &"#;

const WATCH: &str = r#"
# Its own standard output says one thing, at the end.
exec 4>&1 >/dev/null
# Unquoted, to squeeze the spaces: compared with a value `read` has trimmed.
born() { echo $(ps -o lstart= -p "$1" 2>/dev/null); }
pids= devs= servers= folders= nl='
'
tab=$(printf '\t')
while [ "$SECONDS" -lt "$1" ] && IFS=' ' read -r -t $(($1 - SECONDS)) what value; do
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
    unset AGENT_FLEET_INSTANCE XDG_DATA_HOME XDG_CONFIG_HOME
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
echo done >&4
"#;

/// A folder of a test's own whose path leaves room for a socket. A socket path may have 107
/// bytes (103 on a Mac), and `TMPDIR` grows with the name of the agent that tests (#2793).
#[allow(dead_code)]
pub fn short_dir() -> tempfile::TempDir {
    tempfile::Builder::new()
        .prefix("af-")
        .tempdir_in("/tmp")
        .unwrap()
}

#[allow(dead_code)]
impl Watch {
    /// A group of its own: what stops the test's whole group leaves the watcher to work.
    pub fn new() -> Self {
        Self::for_at_most(AT_MOST_S)
    }

    /// As `new`, giving up on the test after `secs` seconds.
    pub fn for_at_most(secs: u32) -> Self {
        let mut launch = Command::new("sh")
            .args(["-c", LAUNCH, "launch", WATCH, &secs.to_string()])
            .process_group(0)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let pipes = (
            launch.stdin.take().unwrap(),
            BufReader::new(launch.stdout.take().unwrap()),
        );
        assert!(launch.wait().unwrap().success());
        Self {
            sh: Some(pipes),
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

    /// The server that `tmux -L name` reaches from this program.
    pub fn tmux_named(&self, name: &str) {
        let dir = std::env::var("TMUX_TMPDIR").unwrap_or_else(|_| "/tmp".into());
        // SAFETY: getuid only reads.
        let uid = unsafe { libc::getuid() };
        self.tmux(Path::new(&format!("{dir}/tmux-{uid}/{name}")));
    }

    /// A folder of this test's own.
    pub fn folder(&self, folder: &Path) {
        self.say("folder", folder.to_str().unwrap());
    }

    fn say(&self, what: &str, value: &str) {
        let mut pipe = &self.sh.as_ref().unwrap().0;
        writeln!(pipe, "{what} {value}").unwrap();
    }
}

impl Drop for Watch {
    /// The same end a stopped run gets, the cleaning of the watcher. It is told so, not left to
    /// the end of the pipe: on a Mac a child that another test starts at the wrong moment holds
    /// the pipe too, for as long as it runs.
    fn drop(&mut self) {
        if let Some((mut pipe, mut said)) = self.sh.take() {
            let _ = writeln!(pipe, "end");
            // `done`, or the end of its output when it is gone.
            let _ = said.read_line(&mut String::new());
        }
        for child in self.kept.get_mut().into_iter().flatten() {
            let _ = child.wait();
        }
    }
}
