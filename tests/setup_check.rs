//! `setup --check` as a person runs it, on a scratch machine: stand-in programs, its own dirs and
//! a port nothing listens on.

#[allow(dead_code)] // Only `write_script` of it is used here.
mod common;

use std::process::Command;

#[test]
fn a_new_machine_is_told_what_to_fix_and_nothing_is_written() {
    let t = tempfile::tempdir().unwrap();
    let (bin, config, data) = (
        t.path().join("bin"),
        t.path().join("config"),
        t.path().join("data"),
    );
    std::fs::create_dir_all(&bin).unwrap();
    for name in ["git", "gh", "herdr", "lsof"] {
        common::write_script(&bin.join(name), "#!/bin/sh\nexit 0\n");
    }
    common::write_script(
        &bin.join("claude"),
        "#!/bin/sh\necho '{\"loggedIn\": false, \"email\": \"a@example.com\"}'\nexit 1\n",
    );
    // Freed at once: nothing listens there.
    let port = std::net::TcpListener::bind("127.0.0.1:0")
        .and_then(|l| l.local_addr())
        .unwrap()
        .port();
    let out = Command::new(env!("CARGO_BIN_EXE_agent-fleet"))
        .args(["setup", "--check"])
        .env_clear()
        .env("PATH", &bin)
        .env("HOME", t.path())
        .env("AGENT_FLEET_CONFIG_DIR", &config)
        .env("AGENT_FLEET_HOME", &data)
        .env("AGENT_FLEET_HUB", format!("http://127.0.0.1:{port}"))
        .output()
        .unwrap();
    let said = String::from_utf8_lossy(&out.stdout);
    let err = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(1), "{said}{err}");
    for line in [
        "  ✓ git\n",
        "  ✓ gh, signed in\n",
        "✗ claude is not signed in: run `claude auth login`",
        "run `agent-fleet setup`",
        "✗ no hub answers at http://127.0.0.1:",
        "✗ no repository is connected",
    ] {
        assert!(said.contains(line), "no {line:?} in:\n{said}");
    }
    assert!(!said.contains("example.com"), "{said}");
    assert!(!config.exists() && !data.exists(), "{said}");
}
