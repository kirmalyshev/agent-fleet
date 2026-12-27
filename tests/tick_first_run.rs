//! #2233: what the built `agent-fleet coordinator tick` keeps as a new machine's baseline.

#![cfg(unix)]

#[allow(dead_code)]
mod common;

use std::path::Path;
use std::process::Command;

const GH: &str = r#"#!/bin/sh
[ -e "$HOME/broken" ] && { echo 'gh: not logged in' >&2; exit 1; }
case "$*" in
  "pr list "*) echo '[
    {"number":1,"title":"green","headRefName":"a","isDraft":false,"url":"u","isCrossRepository":false},
    {"number":2,"title":"red","headRefName":"b","isDraft":false,"url":"u","isCrossRepository":false,
     "statusCheckRollup":[{"status":"COMPLETED","conclusion":"FAILURE","name":"t"}]}]' ;;
  "api repos/o/r --jq .default_branch") echo main ;;
  *) echo '[]' ;;
esac
"#;

/// A tick against a hub nobody listens on: it reads the local replica.
fn tick(t: &Path) -> String {
    tick_with(t, &[])
}

fn tick_with(t: &Path, more: &[&str]) -> String {
    let out = Command::new(env!("CARGO_BIN_EXE_agent-fleet"))
        .args(["coordinator", "tick", "--hub", "http://127.0.0.1:1"])
        .args(more)
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap())
        .env("HOME", t)
        .env("AGENT_FLEET_HOME", t.join("data"))
        .env("AGENT_FLEET_CONFIG_DIR", t.join("cfg"))
        .env("AGENT_FLEET_GH", t.join("gh"))
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    String::from_utf8_lossy(&out.stdout).into_owned()
}

#[test]
fn a_first_baseline_waits_until_every_repository_is_read() {
    let dir = tempfile::tempdir().unwrap();
    let t = dir.path();
    std::fs::create_dir_all(t.join("data")).unwrap();
    std::fs::create_dir_all(t.join("cfg")).unwrap();
    std::fs::write(t.join("data/token"), "test").unwrap();
    let repos = format!("[repos]\n\"o/r\" = \"{}\"\n", t.display());
    std::fs::write(t.join("cfg/fleet.toml"), repos).unwrap();
    // An empty event log stands for the replica.
    rusqlite::Connection::open(t.join("data/replica.db")).unwrap();
    common::write_script(&t.join("gh"), GH);
    let snapshot = t.join("cfg/coordinator-tick.json");

    // Kept now, it would hold no PR, and each would be news once `gh` answers.
    std::fs::write(t.join("broken"), "").unwrap();
    tick(t);
    assert!(
        !snapshot.exists(),
        "kept a baseline of a repository it could not read"
    );

    std::fs::remove_file(t.join("broken")).unwrap();
    tick(t);
    let kept = std::fs::read_to_string(&snapshot).unwrap();
    assert!(kept.contains("pr.o/r#1"), "{kept}");
    assert!(
        !kept.contains("pr.o/r#2"),
        "the failing one stays news: {kept}"
    );
}

/// #2012: a damaged note of the host's `--repo` flags stops no tick: the red PR of a `[repos]`
/// repository is still told.
#[test]
fn a_damaged_note_of_the_hosts_repositories_stops_no_tick() {
    let dir = tempfile::tempdir().unwrap();
    let t = dir.path();
    std::fs::create_dir_all(t.join("data")).unwrap();
    std::fs::create_dir_all(t.join("cfg")).unwrap();
    std::fs::write(t.join("data/token"), "test").unwrap();
    std::fs::write(t.join("data/served-repos.json"), "{").unwrap();
    let repos = format!("[repos]\n\"o/r\" = \"{}\"\n", t.display());
    std::fs::write(t.join("cfg/fleet.toml"), repos).unwrap();
    rusqlite::Connection::open(t.join("data/replica.db")).unwrap();
    common::write_script(&t.join("gh"), GH);

    // The first tick starts the red PR's dwell, which is then taken as long past.
    tick(t);
    let memory = t.join("cfg/coordinator-tick-observed.json");
    let mut observed: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&memory).unwrap()).unwrap();
    observed["entries"]["pr.o/r#2"]["since"] = 0.into();
    std::fs::write(&memory, observed.to_string()).unwrap();
    let told = tick_with(t, &["--dry-run"]);
    assert!(told.contains("pr.o/r#2"), "{told}");
}
