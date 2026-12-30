//! #3016: a computer whose fleet has a name and its hub elsewhere. The host is given the hub's
//! address; the commands in its panes are not, and find it in the file `hub` of the data folder.

#![cfg(unix)]

#[allow(dead_code)]
mod common;

use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

struct Machine {
    watch: common::Watch,
    dir: tempfile::TempDir,
}

impl Machine {
    /// Two homes: the computer with the hub, and the one with the host.
    fn new() -> Self {
        let dir = tempfile::tempdir_in("/tmp").unwrap();
        let watch = common::Watch::new();
        watch.folder(dir.path());
        for sub in ["there/data", "here/data", "here/cfg"] {
            std::fs::create_dir_all(dir.path().join(sub)).unwrap();
            std::fs::write(dir.path().join(sub).join("token"), "tok").unwrap();
        }
        Machine { watch, dir }
    }

    fn at(&self, p: &str) -> PathBuf {
        self.dir.path().join(p)
    }

    /// Nothing of the caller's reaches it, no address of a hub either.
    fn command(&self, home: &str) -> Command {
        let mut c = Command::new(env!("CARGO_BIN_EXE_agent-fleet"));
        c.env_clear()
            .env("PATH", "/usr/bin:/bin:/usr/sbin")
            .env("HOME", self.at(home))
            .env("AGENT_FLEET_CONFIG_DIR", self.at(home).join("cfg"))
            .env("AGENT_FLEET_HOME", self.at(home).join("data"))
            .current_dir(self.dir.path());
        c
    }

    fn hub(&self) -> (String, u32) {
        let socket = common::HubSocket::new();
        let addr = socket.addr.clone();
        let mut hub = self.command("there");
        hub.args(["hub", "--listen", &addr])
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        let hub = socket.spawn(&mut hub, &self.watch);
        let pid = hub.id();
        self.watch.keep(hub);
        (format!("http://{addr}"), pid)
    }

    fn host(&self, hub: &str) -> u32 {
        let log = std::fs::File::create(self.at("host.log")).unwrap();
        let host = self
            .command("here")
            .args(["--instance", "web", "host", "--session", "s"])
            .args(["--host-name", "here", "--hub", hub, "--herdr-socket"])
            .arg(self.at("none.sock"))
            .stdout(Stdio::null())
            .stderr(log)
            .spawn()
            .unwrap();
        let pid = host.id();
        self.watch.process(pid);
        self.watch.keep(host);
        pid
    }

    fn doctor(&self) -> String {
        let mut c = self.command("here");
        let out = c.args(["--instance", "web", "--host-name", "here", "doctor"]);
        String::from_utf8_lossy(&out.output().unwrap().stdout).into_owned()
    }

    fn log(&self) -> String {
        std::fs::read_to_string(self.at("host.log")).unwrap()
    }
}

fn soon(what: &str, mut look: impl FnMut() -> bool) {
    let end = Instant::now() + Duration::from_secs(120);
    while !look() {
        assert!(Instant::now() < end, "never {what}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[test]
fn a_command_in_a_pane_finds_the_hub_that_only_its_host_was_given() {
    let m = Machine::new();
    let (hub, _) = m.hub();
    m.host(&hub);
    soon("the host's start", || m.log().contains("host=here"));
    // What `pane_identity` gives a pane, and no more.
    let command = || {
        let out = m
            .command("here")
            .env("AGENT_FLEET_INSTANCE", "web")
            .env("AGENT_FLEET_AGENT", "agent:here/s/a")
            .args(["state", "--json"])
            .output()
            .unwrap();
        let said = String::from_utf8_lossy(&out.stderr).into_owned();
        // The local copy of the log answers too, when no hub does.
        (
            out.status.success() && !said.contains("local replica"),
            said,
        )
    };
    let end = Instant::now() + Duration::from_secs(30);
    let mut last = command();
    while !last.0 && Instant::now() < end {
        std::thread::sleep(Duration::from_millis(200));
        last = command();
    }
    assert!(last.0, "{}\n{}", last.1, m.log());
    let file = std::fs::read_to_string(m.at("here/data/hub")).unwrap();
    assert_eq!(file.trim(), hub);
}

fn end(pid: u32) {
    // SAFETY: a child of this test that nobody has waited for, so the number is still its own.
    assert_eq!(unsafe { libc::kill(pid as i32, libc::SIGKILL) }, 0);
}

/// The hub moved: its host is started with the new address and goes on, and the file is as it was.
#[test]
fn doctor_names_an_old_address_whoever_wrote_it_and_what_to_write() {
    let m = Machine::new();
    let file = m.at("here/data/hub");
    let (old, old_hub) = m.hub();
    let host = m.host(&old);
    soon("the file", || file.exists());
    assert!(!m.doctor().contains("this file names the hub"));
    end(host);
    end(old_hub);
    let (new, new_hub) = m.hub();
    m.host(&new);
    let line = |says: &str| {
        format!(
            "this file names the hub at {says}, which does not answer to this fleet's token; the \
             host on this computer uses {new}. Commands that are given no address go by it and \
             fail: write {new} into it"
        )
    };
    // The output is wrapped or not: the words count.
    let words = |s: &str| s.split_whitespace().collect::<Vec<_>>().join(" ");
    let said = || words(&m.doctor());
    soon("the line", || said().contains(&words(&line(&old))));
    assert!(said().contains(&format!("here:{}", file.display())));
    assert!(m.log().contains("the file is left as it is"), "{}", m.log());
    assert_eq!(std::fs::read_to_string(&file).unwrap().trim(), old);
    // One that a person wrote: the same words.
    std::fs::write(&file, "http://127.0.0.1:1\n").unwrap();
    assert!(said().contains(&words(&line("http://127.0.0.1:1"))));
    // What it says to do puts it right.
    std::fs::write(&file, format!("{new}\n")).unwrap();
    assert!(!said().contains("this file names the hub"));
    // No hub runs: the file may be right, of a tunnel say, and nobody is told to write over it.
    std::fs::write(&file, "http://127.0.0.1:1\n").unwrap();
    assert!(said().contains("this file names the hub"));
    end(new_hub);
    soon("no line", || !said().contains("this file names the hub"));
}

/// A herdr pane is told no fleet: it goes by its session's name once the file is there. Open panes
/// of such a session leave the default fleet then, which is what #3016 asks for.
#[test]
fn an_open_herdr_pane_goes_to_the_fleet_of_its_sessions_name_once_the_file_is_there() {
    let m = Machine::new();
    let root = match std::path::Path::new("/System/Library").exists() {
        true => m.at("here/Library/Application Support/agent-fleet"),
        false => m.at("here/.local/share/agent-fleet"),
    };
    let web = root.join("instances/web");
    std::fs::create_dir_all(&web).unwrap();
    // Two tokens: the hub of `web` refuses the default fleet's.
    std::fs::write(root.join("token"), "the default fleet's").unwrap();
    std::fs::write(root.join("hub"), "http://127.0.0.1:1\n").unwrap();
    std::fs::write(web.join("token"), "tok").unwrap();
    let pane = || {
        let mut c = m.command("here");
        c.env_remove("AGENT_FLEET_HOME").env("HERDR_SESSION", "web");
        let out = c.args(["state", "--json"]).output().unwrap();
        out.status.success()
    };
    assert!(!pane(), "the default fleet's hub is not there");
    let (hub, _) = m.hub();
    let host = m
        .command("here")
        .env_remove("AGENT_FLEET_HOME")
        .args(["--instance", "web", "host", "--session", "web"])
        .args(["--host-name", "here", "--hub", &hub, "--herdr-socket"])
        .arg(m.at("none.sock"))
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    m.watch.process(host.id());
    m.watch.keep(host);
    soon("the file", || web.join("hub").exists());
    assert!(pane());
}
