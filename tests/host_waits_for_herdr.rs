//! #1901: with the host a service, it starts with the computer and herdr only when the person
//! opens it. The host waits, says little, and takes herdr up once it is there.

#![cfg(unix)]

mod common;

use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixListener;
use std::process::{Child, Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

const LIMIT: Duration = Duration::from_secs(90);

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

    let read = || std::fs::read_to_string(at("host.log")).unwrap();
    let started = Instant::now();
    while !read().contains("connect herdr at") {
        assert!(started.elapsed() < LIMIT, "no word of herdr:\n{}", read());
        std::thread::sleep(Duration::from_millis(50));
    }
    let early = read().lines().count();
    // A host that does not pause would write thousands of lines in this time. Only its repeated
    // tries are held tight: a line of its start may come after the count, in any order (#2419).
    std::thread::sleep(Duration::from_secs(5));
    let said = read();
    let more: Vec<&str> = said.lines().skip(early).collect();
    let tries = more.iter().filter(|l| l.contains("; again in ")).count();
    assert!(ends.0[1].try_wait().unwrap().is_none(), "ended:\n{said}");
    // Doubling from 1 s there are three in 5 s; a loaded machine may sleep past a fourth.
    assert!(tries <= 4, "{tries} tries in 5 s:\n{said}");
    assert!(more.len() <= 40, "{} lines in 5 s:\n{said}", more.len());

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
    let asked = rx.recv_timeout(LIMIT);
    assert!(asked.is_ok(), "the host never asked herdr:\n{said}");
}
