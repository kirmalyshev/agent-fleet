//! `setup --check` as a person runs it, on a scratch machine: stand-in programs, its own dirs and
//! a port nothing listens on.

#[allow(dead_code)] // Only `write_script` of it is used here.
mod common;

use std::process::Command;

/// An address nothing is given: a port bound and let go could go to another test's hub.
const NO_HUB: &str = "http://127.0.0.1:1";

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
    let out = Command::new(env!("CARGO_BIN_EXE_agent-fleet"))
        .args(["setup", "--check"])
        .env_clear()
        .env("PATH", &bin)
        .env("HOME", t.path())
        .env("AGENT_FLEET_CONFIG_DIR", &config)
        .env("AGENT_FLEET_HOME", &data)
        .env("AGENT_FLEET_HUB", NO_HUB)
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

#[test]
fn the_guide_is_printed_with_no_settings_hub_or_terminal() {
    let t = tempfile::tempdir().unwrap();
    let setup = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_agent-fleet"))
            .arg("setup")
            .args(args)
            .env_clear()
            .env("HOME", t.path())
            .output()
            .unwrap()
    };
    let out = setup(&["--guide"]);
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        include_str!("../docs/SETUP-GUIDE.md")
    );
    assert_eq!(std::fs::read_dir(t.path()).unwrap().count(), 0);
    for other in [
        &["--check"][..],
        &["--remove"],
        &["--repo", "o/r"],
        &["--checkout", "."],
        &["--program", "p"],
        &["--session", "s"],
        &["--port", "1"],
        &["--agreed", "work-without-asking"],
    ] {
        let out = setup(&[&["--guide"], other].concat());
        let err = String::from_utf8_lossy(&out.stderr);
        assert_eq!(out.status.code(), Some(2), "{other:?}: {err}");
        assert!(err.contains("cannot be used with"), "{other:?}: {err}");
    }
}

/// #2823: `setup` offers the merge mode, and a word nobody knows changes nothing.
#[test]
fn a_merge_mode_is_offered_and_an_unknown_one_changes_nothing() {
    let t = tempfile::tempdir().unwrap();
    let setup = |arg: &[&str]| {
        let out = Command::new(env!("CARGO_BIN_EXE_agent-fleet"))
            .arg("setup")
            .args(arg)
            .env_clear()
            .env("HOME", t.path())
            .env("AGENT_FLEET_CONFIG_DIR", t.path().join("config"))
            .env("AGENT_FLEET_HOME", t.path().join("data"))
            .output()
            .unwrap();
        let said = String::from_utf8_lossy(&[out.stdout, out.stderr].concat()).into_owned();
        (out.status.success(), said)
    };
    let (ok, help) = setup(&["--help"]);
    assert!(ok && help.contains("--agreed"), "{help}");
    assert!(help.contains("--merges"), "{help}");
    let (ok, said) = setup(&["--merges", "later"]);
    assert!(
        !ok && said.contains("--merges takes ask, visible, leads or never, not \"later\""),
        "{said}"
    );
    assert_eq!(std::fs::read_dir(t.path()).unwrap().count(), 0, "{said}");
}

/// #1901: systemd runs the machine and the user's manager does not answer, as over a bare `su`.
#[cfg(target_os = "linux")]
#[test]
fn services_with_no_user_manager_are_refused_with_the_way_out_and_nothing_changes() {
    // A container has no systemd, which is another case with another line.
    if !std::path::Path::new("/run/systemd/system").is_dir() {
        return;
    }
    let t = tempfile::tempdir().unwrap();
    let (bin, config, data) = (
        t.path().join("bin"),
        t.path().join("config"),
        t.path().join("data"),
    );
    std::fs::create_dir_all(&bin).unwrap();
    for name in ["git", "gh", "herdr", "lsof", "claude"] {
        common::write_script(&bin.join(name), "#!/bin/sh\nexit 0\n");
    }
    common::write_script(&bin.join("systemctl"), "#!/bin/sh\nexit 1\n");
    let out = Command::new(env!("CARGO_BIN_EXE_agent-fleet"))
        .args(["setup", "--service", "--agreed", "services"])
        .env_clear()
        .env("PATH", &bin)
        .env("HOME", t.path())
        .env("USER", "u")
        .env("AGENT_FLEET_CONFIG_DIR", &config)
        .env("AGENT_FLEET_HOME", &data)
        .env("AGENT_FLEET_HUB", NO_HUB)
        .output()
        .unwrap();
    let said = String::from_utf8_lossy(&out.stdout);
    assert_eq!(out.status.code(), Some(1), "{said}");
    for line in [
        "service manager does not answer",
        "nothing was changed",
        "run `sudo loginctl enable-linger u`",
    ] {
        assert!(said.contains(line), "no {line:?} in:\n{said}");
    }
    assert!(!config.exists() && !data.exists(), "{said}");
    assert!(!t.path().join(".config").exists(), "{said}");
}

/// #1901: a hub or a host made by hand, or in panes, is not moved to services.
#[cfg(target_os = "linux")]
#[test]
fn services_for_a_fleet_that_already_runs_are_refused_and_nothing_changes() {
    if !std::path::Path::new("/run/systemd/system").is_dir() {
        return;
    }
    let t = tempfile::tempdir().unwrap();
    let (bin, config, data) = (
        t.path().join("bin"),
        t.path().join("config"),
        t.path().join("data"),
    );
    std::fs::create_dir_all(&bin).unwrap();
    for name in ["git", "gh", "herdr", "lsof", "claude", "systemctl"] {
        common::write_script(&bin.join(name), "#!/bin/sh\nexit 0\n");
    }
    let units = t.path().join(".config/systemd/user");
    std::fs::create_dir_all(&units).unwrap();
    std::fs::write(units.join("agent-fleet-hub.service"), "by hand\n").unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_agent-fleet"))
        .args(["setup", "--service", "--agreed", "services"])
        .env_clear()
        .env("PATH", &bin)
        .env("HOME", t.path())
        .env("AGENT_FLEET_CONFIG_DIR", &config)
        .env("AGENT_FLEET_HOME", &data)
        .env("AGENT_FLEET_HUB", NO_HUB)
        .output()
        .unwrap();
    let said = String::from_utf8_lossy(&out.stdout);
    assert_eq!(out.status.code(), Some(1), "{said}");
    assert!(said.contains("cannot move it to services yet"), "{said}");
    assert!(!config.exists() && !data.exists(), "{said}");
    let unit = std::fs::read_to_string(units.join("agent-fleet-hub.service")).unwrap();
    assert_eq!(unit, "by hand\n");
}

/// #1901: what would leave a service dead after a restart is said, and nothing changes.
#[cfg(target_os = "linux")]
#[test]
fn services_are_refused_for_a_temporary_tmux_dir_and_a_temporary_program() {
    if !std::path::Path::new("/run/systemd/system").is_dir() {
        return;
    }
    let t = tempfile::tempdir_in("/tmp").unwrap();
    let (bin, config, data) = (
        t.path().join("bin"),
        t.path().join("config"),
        t.path().join("data"),
    );
    std::fs::create_dir_all(&bin).unwrap();
    std::fs::create_dir_all(&config).unwrap();
    std::fs::write(config.join("fleet.toml"), "mux = \"tmux\"\n").unwrap();
    for name in ["git", "gh", "tmux", "lsof", "claude", "systemctl"] {
        common::write_script(&bin.join(name), "#!/bin/sh\nexit 0\n");
    }
    let run = |program: &std::path::Path, tmux_dir: Option<&std::path::Path>| {
        let mut c = Command::new(program);
        c.args(["setup", "--service", "--agreed", "services"])
            .env_clear()
            .env("PATH", &bin)
            .env("HOME", t.path())
            .env("AGENT_FLEET_CONFIG_DIR", &config)
            .env("AGENT_FLEET_HOME", &data)
            .env("AGENT_FLEET_HUB", "http://127.0.0.1:9");
        if let Some(d) = tmux_dir {
            c.env("TMUX_TMPDIR", d);
        }
        let out = c.output().unwrap();
        assert_eq!(out.status.code(), Some(1), "{out:?}");
        assert!(!data.exists() && !t.path().join(".config").exists());
        String::from_utf8_lossy(&out.stdout).into_owned()
    };
    let copy = t.path().join("agent-fleet");
    common::copy_program(env!("CARGO_BIN_EXE_agent-fleet").as_ref(), &copy);
    let said = run(&copy, None);
    assert!(said.contains("runs from a temporary folder"), "{said}");
    // The built program itself lasts, unless the tree is in a temporary folder too.
    let built = std::path::Path::new(env!("CARGO_BIN_EXE_agent-fleet"));
    if !built.starts_with("/tmp") {
        let said = run(built, Some(t.path()));
        assert!(said.contains("TMUX_TMPDIR is a temporary folder"), "{said}");
    }
}

/// `await_gone` of scripts/setup-e2e.sh, run alone against `port` and the processes `pids`, with
/// one second to wait. Whether it returned success, and what it said.
fn await_gone(port: u16, pids: &[u32]) -> (bool, String) {
    let script = include_str!("../scripts/setup-e2e.sh");
    let (_, rest) = script.split_once("\nawait_gone() {\n").expect("await_gone");
    let (body, _) = rest.split_once("\n}\n").expect("its end");
    let out = Command::new("sh")
        .args([
            "-c",
            &format!("set -eu\nport={port}\nawait_gone() {{\n{body}\n}}\nawait_gone \"$@\""),
            "sh",
        ])
        .args(pids.iter().map(u32::to_string))
        .env("SETUP_E2E_GONE_SECONDS", "1")
        .output()
        .unwrap();
    (out.status.success(), String::from_utf8(out.stderr).unwrap())
}

/// #1563: the wait before the restart ends when the old fleet is gone, and fails by name when its
/// time runs out.
#[test]
fn the_setup_test_waits_for_the_old_hub_and_host_and_names_what_stayed() {
    let held = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let up = held.local_addr().unwrap().port();
    // Nothing listens on port 1, and no other test is given it, as a port freed here could be.
    let refused = 1;
    let mut old = Command::new("sleep").arg("30").spawn().unwrap();
    let pid = old.id();

    let (ok, said) = await_gone(up, &[]);
    assert!(!ok && said.contains("still does not refuse"), "{said}");
    let (ok, said) = await_gone(refused, &[pid]);
    assert!(
        !ok && said.contains(&format!("the old host still runs: {pid}")),
        "{said}"
    );
    old.kill().unwrap();
    old.wait().unwrap();
    let (ok, said) = await_gone(refused, &[pid]);
    assert!(ok, "{said}");
}

/// Waits until `ps` shows each process's command line: right after a spawn it can still be empty.
fn listed(running: &[std::process::Child]) {
    let until = std::time::Instant::now() + std::time::Duration::from_secs(60);
    let shown = |child: &std::process::Child| {
        let out = Command::new("ps")
            .args(["-ww", "-o", "args=", "-p", &child.id().to_string()])
            .output()
            .unwrap();
        String::from_utf8_lossy(&out.stdout).contains("bin/agent-fleet ")
    };
    while !running.iter().all(shown) {
        assert!(std::time::Instant::now() < until, "ps never showed them");
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
}

/// The host is found by its command line, as `setup` types it: not by what another fleet runs.
#[test]
fn the_setup_test_finds_the_hosts_that_run_its_own_program_only() {
    let script = include_str!("../scripts/setup-e2e.sh");
    let (_, rest) = script.split_once("\nhosts() {\n").expect("hosts");
    let (body, _) = rest.split_once("\n}\n").expect("its end");
    let t = tempfile::tempdir().unwrap();
    let other = tempfile::tempdir().unwrap();
    // `sh` under the program's name, running a file called as the command is: it waits on stdin.
    let start = |dir: &std::path::Path, command: &str| {
        std::fs::create_dir_all(dir.join("bin")).unwrap();
        let program = dir.join("bin/agent-fleet");
        if !program.exists() {
            std::os::unix::fs::symlink("/bin/sh", &program).unwrap();
        }
        std::fs::write(dir.join(command), "read x\n").unwrap();
        Command::new(program)
            .args([command, "--session", "default"])
            .current_dir(dir)
            .stdin(std::process::Stdio::piped())
            .spawn()
            .unwrap()
    };
    let mut running = [
        start(t.path(), "host"),
        start(t.path(), "hub"),
        start(other.path(), "host"),
    ];
    listed(&running);
    let out = Command::new("sh")
        .args(["-c", &format!("set -eu\nhosts() {{\n{body}\n}}\nhosts")])
        .env("t", t.path())
        .output()
        .unwrap();
    let found = String::from_utf8(out.stdout).unwrap();
    for child in &mut running {
        child.kill().unwrap();
        child.wait().unwrap();
    }
    assert_eq!(found, format!("{}\n", running[0].id()));
}

/// #2227: of the two words for where the coordinator sits only one can be meant.
#[test]
fn both_words_for_the_coordinators_place_stop_setup_before_anything() {
    let t = tempfile::tempdir().unwrap();
    let (bin, config, data) = (
        t.path().join("bin"),
        t.path().join("config"),
        t.path().join("data"),
    );
    std::fs::create_dir_all(&bin).unwrap();
    for name in ["git", "gh", "herdr", "lsof", "claude"] {
        common::write_script(&bin.join(name), "#!/bin/sh\nexit 0\n");
    }
    let out = Command::new(env!("CARGO_BIN_EXE_agent-fleet"))
        .args(["setup", "--agreed", "coordinator-in-t3code"])
        .args(["--agreed", "coordinator-in-herdr"])
        .env_clear()
        .env("PATH", &bin)
        .env("HOME", t.path())
        .env("AGENT_FLEET_CONFIG_DIR", &config)
        .env("AGENT_FLEET_HOME", &data)
        .env("AGENT_FLEET_HUB", NO_HUB)
        .output()
        .unwrap();
    let said = String::from_utf8_lossy(&out.stdout);
    assert_eq!(out.status.code(), Some(1), "{said}");
    for line in [
        "only one can be meant",
        "nothing was changed",
        "give one of them",
    ] {
        assert!(said.contains(line), "no {line:?} in:\n{said}");
    }
    assert!(!config.exists() && !data.exists(), "{said}");
}
