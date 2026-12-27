//! A repository that is not on GitHub is never asked of `gh`, so `doctor --apply` closes no
//! pull request for it (#2141).

#![cfg(unix)]

#[allow(dead_code)]
mod common;

use std::process::Command;

#[test]
fn doctor_asks_gh_nothing_about_a_onedev_repository() {
    let dir = tempfile::tempdir().unwrap();
    let t = dir.path();
    for sub in ["data", "cfg", "co"] {
        std::fs::create_dir_all(t.join(sub)).unwrap();
    }
    std::fs::write(t.join("data/token"), "test").unwrap();
    std::fs::write(t.join("onedev-token"), "test").unwrap();
    let at = t.display();
    let fleet = format!(
        "brief = \"b.md\"\n[profiles.p]\nkind = \"claude\"\n[[rules]]\nprofile = \"p\"\n\
         [orphan_pr]\nrepos = [\"o/r\", \"team/app\"]\napply = true\n\
         [repos]\n\"o/r\" = \"{at}\"\n\"team/app\" = \"{at}/co\"\n\
         [forge.\"team/app\"]\nkind = \"onedev\"\nurl = \"http://127.0.0.1:1/team/app\"\n\
         token_file = \"{at}/onedev-token\"\n"
    );
    std::fs::write(t.join("cfg/fleet.toml"), &fleet).unwrap();
    // An empty event log stands for the replica.
    rusqlite::Connection::open(t.join("data/replica.db")).unwrap();
    let log = t.join("asked");
    let gh = format!("#!/bin/sh\necho \"$*\" >> '{}'\necho '[]'\n", log.display());
    common::write_script(&t.join("gh"), &gh);
    let out = Command::new(env!("CARGO_BIN_EXE_agent-fleet"))
        .args(["doctor", "--apply", "--hub", "http://127.0.0.1:1"])
        .current_dir(t.join("cfg"))
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap())
        .env("HOME", t)
        .env("AGENT_FLEET_HOME", t.join("data"))
        .env("AGENT_FLEET_CONFIG_DIR", t.join("cfg"))
        .env("AGENT_FLEET_GH", t.join("gh"))
        .output()
        .unwrap();
    let asked = std::fs::read_to_string(&log).unwrap_or_default();
    // The control: the check ran and asked for the repository that is on GitHub.
    assert!(asked.contains("-R o/r "), "{asked}\n{out:?}");
    assert!(!asked.contains("team/app"), "{asked}");
}
