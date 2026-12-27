//! #1361: the built `agent-fleet coordinator tick` records that it ran only when it completes.

use std::path::Path;
use std::process::Command;

/// A tick against a hub nobody listens on: it reads the local replica, or fails without one.
fn tick(t: &Path, args: &[&str]) -> bool {
    Command::new(env!("CARGO_BIN_EXE_agent-fleet"))
        .args(["coordinator", "tick", "--hub", "http://127.0.0.1:1"])
        .args(args)
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap())
        .env("HOME", t)
        .env("AGENT_FLEET_HOME", t.join("data"))
        .env("AGENT_FLEET_CONFIG_DIR", t.join("cfg"))
        .output()
        .unwrap()
        .status
        .success()
}

#[test]
fn only_a_completed_tick_that_is_not_a_dry_run_counts() {
    let dir = tempfile::tempdir().unwrap();
    let t = dir.path();
    std::fs::create_dir_all(t.join("data")).unwrap();
    std::fs::create_dir_all(t.join("cfg")).unwrap();
    std::fs::write(t.join("data/token"), "test").unwrap();
    std::fs::write(
        t.join("cfg/fleet.toml"),
        "[coordinator_tick]\nprs = false\n",
    )
    .unwrap();
    let ran = t.join("cfg/coordinator-tick-completed");

    assert!(!tick(t, &[]), "no hub and no replica");
    assert!(!ran.exists(), "a failed tick is not a run");

    // An empty event log stands for the replica.
    rusqlite::Connection::open(t.join("data/replica.db")).unwrap();
    assert!(tick(t, &["--dry-run"]));
    assert!(!ran.exists(), "a dry run is not a run");
    assert!(tick(t, &[]), "a quiet tick");
    assert!(ran.exists());
}
