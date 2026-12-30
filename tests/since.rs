//! #2968: since when a machine has a fleet is on the disk before a host leaves anything there.
//! Its first cleanup comes after its copy of the log is open, so the order is proven by that.

#![cfg(unix)]

#[allow(dead_code)]
mod common;

use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

const LIMIT: Duration = Duration::from_secs(60);

struct Machine {
    watch: common::Watch,
    dir: tempfile::TempDir,
}

impl Machine {
    fn new() -> Self {
        // A short folder: a socket's path has a limit.
        let dir = tempfile::tempdir_in("/tmp").unwrap();
        let watch = common::Watch::new();
        watch.folder(dir.path());
        for sub in ["h", "cfg", "data"] {
            std::fs::create_dir(dir.path().join(sub)).unwrap();
        }
        Machine { watch, dir }
    }

    fn at(&self, p: &str) -> PathBuf {
        self.dir.path().join(p)
    }

    /// Nothing of the caller's: a HOME and a data folder of its own.
    fn command(&self) -> Command {
        let mut c = Command::new(env!("CARGO_BIN_EXE_agent-fleet"));
        c.env_clear()
            .env("PATH", "/usr/bin:/bin:/usr/sbin")
            .env("HOME", self.at("h"))
            .env("AGENT_FLEET_CONFIG_DIR", self.at("cfg"))
            .env("AGENT_FLEET_HOME", self.at("data"))
            .current_dir(self.dir.path());
        c
    }

    fn host(&self) -> Child {
        let log = std::fs::File::create(self.at("host.log")).unwrap();
        let child = self
            .command()
            .args(["host", "--session", "s", "--hub", "http://127.0.0.1:1"])
            .arg("--herdr-socket")
            .arg(self.at("none.sock"))
            .stdout(Stdio::null())
            .stderr(log)
            .spawn()
            .unwrap();
        self.watch.process(child.id());
        child
    }

    fn doctor(&self) -> String {
        let out = self.command().arg("doctor").output().unwrap();
        String::from_utf8_lossy(&out.stdout).into_owned()
    }

    fn log(&self) -> String {
        std::fs::read_to_string(self.at("host.log")).unwrap()
    }

    /// The root of the data folder under this HOME, as the platform has it.
    fn root(&self) -> PathBuf {
        match Path::new("/System/Library").exists() {
            true => self.at("h/Library/Application Support/agent-fleet"),
            false => self.at("h/.local/share/agent-fleet"),
        }
    }
}

fn soon(what: &str, mut look: impl FnMut() -> bool) {
    let end = Instant::now() + LIMIT;
    while !look() {
        assert!(Instant::now() < end, "never {what}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[test]
fn a_host_writes_the_line_first_and_no_restart_moves_it() {
    let m = Machine::new();
    // A host needs a token; it is no trace of a fleet.
    std::fs::write(m.at("data/token"), "t").unwrap();
    assert!(m.doctor().contains("not noted yet since when"));
    let file = m.root().join("fleet-since.json");
    let mut lines = Vec::new();
    for _ in 0..2 {
        let mut host = m.host();
        soon("the log's copy", || m.at("data/replica.db").exists());
        // The copy is there: so is the line.
        lines.push(std::fs::read_to_string(&file).unwrap());
        host.kill().unwrap();
        host.wait().unwrap();
    }
    assert!(lines[0].contains(r#""state":"since""#), "{lines:?}");
    assert_eq!(lines[0], lines[1]);
    assert!(m.doctor().contains("this computer has a fleet since 20"));

    // An older fleet: its log is there, and no line.
    std::fs::remove_file(&file).unwrap();
    let mut host = m.host();
    soon("the line", || file.exists());
    host.kill().unwrap();
    host.wait().unwrap();
    let line = std::fs::read_to_string(&file).unwrap();
    assert_eq!(line, r#"{"state":"existing"}"#);

    std::fs::write(&file, r#"{"state":"later"}"#).unwrap();
    let said = m.doctor();
    assert!(said.contains("counts as older than the fleet"), "{said}");
}

/// With the line refused, nothing the host makes may be there: its log's copy would make a new
/// machine an old one at the next start.
#[test]
fn a_host_that_cannot_write_the_line_leaves_nothing_and_ends() {
    if !Path::new("/dev/full").exists() {
        return;
    }
    let m = Machine::new();
    std::fs::write(m.at("data/token"), "t").unwrap();
    std::fs::create_dir_all(m.root()).unwrap();
    std::os::unix::fs::symlink("/dev/full", m.root().join("fleet-since.json.tmp")).unwrap();
    let mut host = m.host();
    let mut ended = None;
    soon("the host's end", || {
        ended = host.try_wait().unwrap();
        ended.is_some()
    });
    assert!(!ended.unwrap().success());
    assert!(m.log().contains("free some space"), "{}", m.log());
    assert!(!m.at("data/replica.db").exists());
}
