//! A guard that hangs refuses by itself: a program that passes a call whose hook runs over its
//! limit must never get there.

use std::io::Read;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

#[test]
fn a_guard_that_hangs_refuses_by_itself() {
    let home = tempfile::tempdir().unwrap();
    let mut guard = Command::new(env!("CARGO_BIN_EXE_agent-fleet"))
        .args(["hook", "bash"])
        .env("AGENT_FLEET_HOME", home.path())
        .env("AGENT_FLEET_HOOK_SECS", "1")
        .stdin(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    // Its input never ends, so it waits for the rest of the call.
    let input = guard.stdin.take();
    let began = Instant::now();
    let ended = loop {
        if let Some(status) = guard.try_wait().unwrap() {
            break Some(status);
        }
        if began.elapsed() > Duration::from_secs(30) {
            guard.kill().unwrap();
            guard.wait().unwrap();
            break None;
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    drop(input);
    let mut said = String::new();
    guard
        .stderr
        .take()
        .unwrap()
        .read_to_string(&mut said)
        .unwrap();
    assert_eq!(ended.expect("it still hangs").code(), Some(2), "{said}");
    assert!(said.contains("no answer after 1 s"), "{said}");
}

/// Without the variable, and with one it cannot read, nothing changes.
#[test]
fn a_guard_that_answers_in_time_is_not_cut() {
    let home = tempfile::tempdir().unwrap();
    for secs in ["60", "soon"] {
        let out = Command::new(env!("CARGO_BIN_EXE_agent-fleet"))
            .args(["hook", "bash"])
            .env("AGENT_FLEET_HOME", home.path())
            .env("AGENT_FLEET_HOOK_SECS", secs)
            .stdin(Stdio::null())
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(0), "{out:?}");
    }
}
