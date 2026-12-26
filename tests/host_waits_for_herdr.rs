//! #1901: with the host a service, it starts with the computer and herdr only when the person
//! opens it. The host waits, says little, and takes herdr up once it is there.

#![cfg(unix)]

mod common;

use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixListener;
use std::process::{Child, Command, Stdio};
use std::sync::mpsc;
use std::time::Duration;

struct Ends(Vec<Child>);

impl Drop for Ends {
    fn drop(&mut self) {
        for child in &mut self.0 {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

#[test]
fn a_host_with_no_herdr_waits_quietly_and_takes_it_up() {
    // A short folder: a socket's path has a limit.
    let dir = tempfile::tempdir_in("/tmp").unwrap();
    let at = |p: &str| dir.path().join(p);
    let command = || {
        let mut c = Command::new(env!("CARGO_BIN_EXE_agent-fleet"));
        c.env_clear()
            .env("PATH", "/usr/bin:/bin:/usr/sbin")
            .env("HOME", at("h"))
            .env("AGENT_FLEET_CONFIG_DIR", at("cfg"))
            .env("AGENT_FLEET_HOME", at("data"))
            .current_dir(dir.path());
        c
    };
    for sub in ["h", "cfg", "data"] {
        std::fs::create_dir(at(sub)).unwrap();
    }
    assert!(command().arg("init").output().unwrap().status.success());

    let socket = common::HubSocket::new();
    let url = format!("http://{}", socket.addr);
    let mut hub = command();
    hub.args(["hub", "--listen", &socket.addr])
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    let mut ends = Ends(vec![socket.spawn(&mut hub)]);
    let log = std::fs::File::create(at("host.log")).unwrap();
    let herdr = at("herdr.sock");
    let host = command()
        .args(["host", "--session", "default", "--hub", &url])
        .arg("--herdr-socket")
        .arg(&herdr)
        .stdout(Stdio::null())
        .stderr(log)
        .spawn()
        .unwrap();
    ends.0.push(host);

    let lines = || {
        std::fs::read_to_string(at("host.log"))
            .unwrap()
            .lines()
            .count()
    };
    std::thread::sleep(Duration::from_secs(10));
    let early = lines();
    std::thread::sleep(Duration::from_secs(20));
    let later = lines();
    let said = std::fs::read_to_string(at("host.log")).unwrap();
    assert!(ends.0[1].try_wait().unwrap().is_none(), "ended:\n{said}");
    assert!(
        later - early <= 10,
        "{} lines in 20 s:\n{said}",
        later - early
    );

    let listener = UnixListener::bind(&herdr).unwrap();
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let mut line = String::new();
            let mut reader = BufReader::new(stream);
            if reader.read_line(&mut line).is_ok() && !line.is_empty() {
                let _ = reader.get_mut().write_all(b"{\"result\":{}}\n");
                let _ = tx.send(line);
            }
        }
    });
    let asked = rx.recv_timeout(Duration::from_secs(90));
    assert!(asked.is_ok(), "the host never asked herdr:\n{said}");
}
