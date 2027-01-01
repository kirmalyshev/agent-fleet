//! #1828: the built `agent-fleet` starts the coordinator in `[coordinator] cwd`, and works on a
//! connected repository from a folder that is no git checkout.

use std::path::Path;
use std::process::{Command, Output};

#[path = "common/mod.rs"]
#[allow(dead_code)]
mod common;

fn run(t: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_agent-fleet"))
        .args(args)
        .current_dir(t)
        .env_clear()
        .env("PATH", common::path_without_agents(&t.join("bin")))
        .env("HOME", t)
        .env("AGENT_FLEET_HOME", t.join("data"))
        .env("AGENT_FLEET_CONFIG_DIR", t.join("cfg"))
        .env("HERDR_SESSION", "s")
        .env("GIT_CEILING_DIRECTORIES", t)
        .output()
        .unwrap()
}

#[test]
fn the_coordinator_starts_in_the_configured_folder_and_a_missing_one_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let t = std::fs::canonicalize(dir.path()).unwrap();
    for d in ["bin", "cfg", "data", "repos"] {
        std::fs::create_dir_all(t.join(d)).unwrap();
    }
    common::write_script(&t.join("bin/claude"), "#!/bin/sh\npwd\n");
    let set = |cwd: &Path| {
        let toml = format!("[coordinator]\ncwd = {:?}\n", cwd.display().to_string());
        std::fs::write(t.join("cfg/fleet.toml"), toml).unwrap();
        run(&t, &["coordinator", "claude"])
    };

    let out = set(&t.join("repos"));
    assert!(out.status.success(), "{out:?}");
    assert_eq!(
        String::from_utf8_lossy(&out.stdout).trim(),
        t.join("repos").display().to_string()
    );

    let out = set(&t.join("gone"));
    assert!(!out.status.success(), "{out:?}");
    assert!(out.stdout.is_empty(), "claude was not started: {out:?}");
    assert!(String::from_utf8_lossy(&out.stderr).contains("coordinator.cwd"));
}

/// The program's own file is taken away as it starts, and no other is on the `PATH`.
#[cfg(target_os = "linux")]
#[test]
fn a_coordinator_whose_guard_cannot_be_found_is_not_started() {
    let dir = tempfile::tempdir().unwrap();
    let t = std::fs::canonicalize(dir.path()).unwrap();
    for d in ["bin", "cfg", "data"] {
        std::fs::create_dir_all(t.join(d)).unwrap();
    }
    common::write_script(&t.join("bin/claude"), "#!/bin/sh\necho started\n");
    let own = t.join("agent-fleet");
    let start = |line: &str| {
        std::fs::copy(env!("CARGO_BIN_EXE_agent-fleet"), &own).unwrap();
        Command::new("sh")
            .args(["-c", line])
            .current_dir(&t)
            .env_clear()
            .env("PATH", common::path_without_agents(&t.join("bin")))
            .env("HOME", &t)
            .env("AGENT_FLEET_HOME", t.join("data"))
            .env("AGENT_FLEET_CONFIG_DIR", t.join("cfg"))
            .output()
            .unwrap()
    };
    let out = start(
        "exec 3<./agent-fleet && rm ./agent-fleet && exec /proc/self/fd/3 coordinator claude",
    );
    let said = String::from_utf8_lossy(&out.stderr);
    assert!(said.contains("claude is not started"), "{out:?}");
    assert!(said.contains(&own.display().to_string()), "{said}");
    assert!(!out.status.success() && out.stdout.is_empty(), "{out:?}");
    assert!(!t.join("cfg/lean").exists(), "no settings were written");

    let out = start("exec ./agent-fleet coordinator claude");
    assert_eq!(out.stdout, b"started\n", "{out:?}");
}

#[test]
fn spawn_works_from_a_folder_above_the_checkouts() {
    let dir = tempfile::tempdir().unwrap();
    let t = std::fs::canonicalize(dir.path()).unwrap();
    for d in ["bin", "cfg", "data", "repos/r"] {
        std::fs::create_dir_all(t.join(d)).unwrap();
    }
    let git = Command::new("git")
        .args(["init", "-q"])
        .arg(t.join("repos/r"))
        .status()
        .unwrap();
    assert!(git.success());
    let toml = format!(
        "brief = \"brief.md\"\n[profiles.p]\nkind = \"claude\"\nprefix = \"p-\"\n\
         [[rules]]\nprofile = \"p\"\n[repos]\n\"o/r\" = {:?}\n",
        t.join("repos/r").display().to_string()
    );
    std::fs::write(t.join("cfg/fleet.toml"), toml).unwrap();
    std::fs::write(t.join("cfg/brief.md"), "b").unwrap();
    // No hub listens: an empty event log stands for the fleet's state.
    std::fs::write(t.join("data/token"), "test").unwrap();
    rusqlite::Connection::open(t.join("data/replica.db")).unwrap();

    let out = run(
        &t,
        &[
            "--hub",
            "http://127.0.0.1:1",
            "spawn",
            "o/r",
            "--title",
            "x",
            "--dry-run",
        ],
    );
    assert!(out.status.success(), "{out:?}");
}
