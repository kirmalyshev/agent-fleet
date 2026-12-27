//! `agent-fleet setup` on a tmux machine where something is there already: run again, after
//! `--remove`, beside a host. The other half is `setup_tmux.rs`.
//! `cargo test` runs one file after the other, and each test here is a whole fleet: in one file
//! they starve each other on a small runner.

#![cfg(unix)]

#[allow(dead_code)]
mod common;
#[allow(dead_code)]
mod setup_home;

use setup_home::{soon, tmux_machine};
use std::process::Stdio;

/// claude's trust question is the person's to answer, so `setup` stops before it starts anything.
#[test]
fn an_untrusted_folder_stops_setup_before_anything_starts() {
    let Some(home) = tmux_machine() else { return };
    // A claude that never ran here: it has no config, and asks.
    std::fs::remove_file(home.at("h/.claude.json")).unwrap();

    let out = home.setup(&["--session", "kept"]);
    let said = String::from_utf8_lossy(&out.stdout);
    assert!(!out.status.success(), "{said}");
    let folder = home.at("repo").canonicalize().unwrap();
    for part in [
        "setup has started nothing yet",
        &folder.display().to_string(),
        "&& claude\n",
        "Trust your folder:  cd ",
    ] {
        assert!(said.contains(part), "no {part:?} in:\n{said}");
    }
    let windows = home
        .command("tmux")
        .args(["list-windows", "-a", "-F", "#{window_name}"])
        .output()
        .unwrap();
    let windows = String::from_utf8_lossy(&windows.stdout);
    assert!(!windows.lines().any(|w| w == "coordinator"), "{windows}");

    // The person answers, and the printed command is run as it stands, from elsewhere.
    let (_, again) = said
        .split_once("yes added to it:\n")
        .unwrap_or_else(|| panic!("{said}"));
    let trusted = serde_json::json!({ "projects": {
        folder.to_string_lossy(): { "hasTrustDialogAccepted": true }
    }, "hasCompletedOnboarding": true});
    std::fs::write(home.at("h/.claude.json"), trusted.to_string()).unwrap();
    let run = home
        .command("sh")
        .args(["-c", again.trim()])
        .current_dir(home.at("h"))
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    home.watch.process(run.id());
    let out = run.wait_with_output().unwrap();
    let said = String::from_utf8_lossy(&out.stdout);
    assert!(
        out.status.success() && said.contains("the coordinator is up"),
        "{said}\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let written = std::fs::read_to_string(home.at("cfg/fleet.toml")).unwrap();
    assert!(written.starts_with("session = \"kept\"\n"), "{written}");
    home.remove_in_a_terminal();
}

#[test]
fn a_persons_window_outlives_remove_and_a_host_gone_before_is_not_noted() {
    let Some(home) = tmux_machine() else { return };
    let out = home.setup(&[]);
    assert!(out.status.success(), "{out:?}");
    home.kill_the_host();

    let own = home
        .command("tmux")
        .args(["new-session", "-d", "-s", "theirs", "sleep 600"])
        .output()
        .unwrap();
    assert!(own.status.success(), "{own:?}");

    let said = home.remove_in_a_terminal();
    // A host that was gone before is not noted as ended by this run: the note would cover a host
    // of 0.1.2 that somebody started by hand, and the next `setup` would start a second.
    assert!(!home.at("data/host-ended").exists());
    assert!(!said.contains("left "), "{said}");
    assert_eq!(home.sessions().as_deref(), Some("theirs"));
}

/// The host that `--remove` ended reported a moment ago: `setup` starts one all the same. A
/// `--remove` broken off after it closed the windows leaves an empty server: the next ends it.
#[test]
fn setup_at_once_after_remove_starts_a_host_and_a_left_empty_server_ends() {
    let Some(home) = tmux_machine() else { return };
    let out = home.setup(&[]);
    assert!(out.status.success(), "{out:?}");
    home.remove_in_a_terminal();
    let out = home.setup(&[]);
    let said = String::from_utf8_lossy(&out.stdout);
    assert!(
        out.status.success() && said.contains("started the host"),
        "{said}"
    );
    assert!(said.contains("the coordinator is up"), "{said}");
    assert!(!said.contains("for its next report"), "{said}");

    let listed = home
        .command("tmux")
        .args(["list-windows", "-a", "-F", "#{window_id}"])
        .output()
        .unwrap();
    for window in String::from_utf8_lossy(&listed.stdout).lines() {
        let closed = home
            .command("tmux")
            .args(["kill-window", "-t", window])
            .output()
            .unwrap();
        assert!(closed.status.success(), "{closed:?}");
    }
    assert_eq!(home.sessions().as_deref(), Some(""), "the server stays");

    soon("removed", || {
        let (ok, said) = home.agent_fleet(&["setup", "--remove"]);
        (ok && said.contains("Kept: the settings")).then_some(())
    });
    soon("the server's end", || {
        home.sessions().is_none().then_some(())
    });
}

/// A `spawn` that `setup` gave up on stays with the hub: the next `setup` waits for that one.
#[test]
fn setup_waits_for_a_coordinator_already_asked_for_and_asks_no_second() {
    let Some(home) = tmux_machine() else { return };
    let out = home.setup(&[]);
    let said = String::from_utf8_lossy(&out.stdout);
    let id = said
        .split("the coordinator is up (")
        .nth(1)
        .and_then(|rest| rest.split(')').next())
        .unwrap_or_else(|| panic!("{said}"))
        .to_string();
    let tmux = |args: &[&str]| {
        let out = home.command("tmux").args(args).output().unwrap();
        String::from_utf8_lossy(&out.stdout).into_owned()
    };
    tmux(&["kill-window", "-t", "fleet:coordinator"]);
    let gone = (0..60).any(|_| {
        std::thread::sleep(std::time::Duration::from_secs(1));
        !home.agent_fleet(&["ps"]).1.contains(&id)
    });
    assert!(gone, "{}", home.agent_fleet(&["ps"]).1);
    // The host is suspended in its pane: it runs, and answers nothing yet.
    tmux(&["send-keys", "-t", "fleet:host", "C-z"]);
    let me = id.replace("/coordinator", "/me");
    let (ok, said) = home.agent_fleet(&[
        "spawn",
        "o/r",
        "--title",
        "coordinator",
        "--name",
        "coordinator",
        "--level",
        "root-coordinator",
        "--as",
        &me,
        "--no-wait",
    ]);
    assert!(ok, "{said}");

    let out = std::thread::scope(|scope| {
        let again = scope.spawn(|| home.setup(&[]));
        std::thread::sleep(std::time::Duration::from_secs(8));
        tmux(&["send-keys", "-t", "fleet:host", "fg", "Enter"]);
        again.join().unwrap()
    });
    let said = String::from_utf8_lossy(&out.stdout);
    assert!(
        out.status.success() && said.contains("the coordinator is up"),
        "{said}"
    );
    let windows = tmux(&["list-windows", "-a", "-F", "#{window_name}"]);
    assert_eq!(windows.matches("coordinator").count(), 1, "{windows}");
    let state: serde_json::Value =
        serde_json::from_str(&home.agent_fleet(&["state", "--json"]).1).unwrap();
    let asked = state["spawns"].as_object().unwrap().values();
    let asked = asked
        .filter(|s| s["request"]["agent"] == id.as_str())
        .count();
    assert_eq!(asked, 2, "the first start's and the pending one");
    // The pending one was asked for by hand as `/me`: it is closed only after the question.
    let said = home.remove_in_a_terminal();
    assert!(
        said.contains("The coordinator is running. Close it (yes/no)"),
        "{said}"
    );
    assert!(said.contains("closed the coordinator's pane"), "{said}");
}

/// A host that `setup` has no record of, as one started by hand, is seen: none beside it.
#[test]
fn a_host_that_setup_did_not_start_is_not_doubled() {
    let Some(mut home) = tmux_machine() else {
        return;
    };
    home.env.push(("AGENT_FLEET_TEST_HEALTH_S", "4"));
    let out = home.setup(&[]);
    assert!(out.status.success(), "{out:?}");
    let file = home.at("data/setup.json");
    let mut made: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
    let panes = made["panes"].as_array_mut().unwrap();
    panes.retain(|p| p["role"] != "host");
    std::fs::write(&file, made.to_string()).unwrap();
    let windows = || {
        let out = home
            .command("tmux")
            .args(["list-windows", "-a", "-F", "#{window_name}"])
            .output()
            .unwrap();
        String::from_utf8_lossy(&out.stdout).into_owned()
    };
    let before = windows();

    // The second time as for a host that holds no lock, as one of 0.1.2: it waits for the
    // host's next report.
    for waits in [false, true] {
        let out = home.setup(&[]);
        let said = String::from_utf8_lossy(&out.stdout);
        assert!(
            out.status.success() && !said.contains("started the host"),
            "{said}"
        );
        assert_eq!(said.contains("for its next report"), waits, "{said}");
        assert_eq!(windows(), before);
        let _ = std::fs::remove_file(home.at("data/served-repos.lock"));
    }
}

/// #2379 on a busy computer: a coordinator that comes out of the queue while `setup` waits is
/// written down all the same.
#[test]
fn remove_takes_a_coordinator_that_came_out_of_the_queue() {
    let Some(mut home) = tmux_machine() else {
        return;
    };
    home.env.push(("AGENT_FLEET_TEST_QUEUE_S", "3"));
    home.limit_load("0.000001");
    let out = std::thread::scope(|scope| {
        let setup = scope.spawn(|| home.setup(&[]));
        let queued = (0..60).any(|_| {
            std::thread::sleep(std::time::Duration::from_secs(1));
            let state = home.agent_fleet(&["state", "--json"]).1;
            serde_json::from_str::<serde_json::Value>(&state)
                .is_ok_and(|s| s["queued"].as_object().is_some_and(|q| !q.is_empty()))
        });
        home.limit_load("100000.0");
        let out = setup.join().unwrap();
        assert!(queued, "never queued");
        out
    });
    let said = String::from_utf8_lossy(&out.stdout);
    assert!(
        out.status.success() && said.contains("the coordinator is up"),
        "{said}"
    );
    let said = home.remove_in_a_terminal();
    assert!(said.contains("closed the coordinator's pane"), "{said}");
}

/// The wait that a queued coordinator is given is for its turn: one whose turn comes late in it
/// has a wait of its own for the start.
#[test]
fn a_coordinator_that_leaves_the_queue_late_has_time_to_start() {
    let Some(mut home) = tmux_machine() else {
        return;
    };
    home.env.push(("AGENT_FLEET_TEST_QUEUE_S", "3"));
    home.env.push(("AGENT_FLEET_TEST_ROLE_WAIT_S", "20"));
    // The wait for the start itself is long: only the first one has to be too short for it.
    home.env.push(("AGENT_FLEET_TEST_LEFT_QUEUE_WAIT_S", "90"));
    std::fs::write(home.at("h/start-s"), "15").unwrap();
    home.limit_load("0.000001");
    let out = std::thread::scope(|scope| {
        let setup = scope.spawn(|| home.setup(&[]));
        soon("queued", || {
            let state = home.agent_fleet(&["state", "--json"]).1;
            let state = serde_json::from_str::<serde_json::Value>(&state).ok()?;
            state["queued"].as_object()?.keys().next().map(drop)
        });
        // 6 of the 20 s are gone: the 15 s start does not fit in the rest, and the turn comes
        // well inside them (a pass every 3 s, on a host that looks every 5 s).
        std::thread::sleep(std::time::Duration::from_secs(6));
        home.limit_load("100000.0");
        setup.join().unwrap()
    });
    let said = String::from_utf8_lossy(&out.stdout);
    assert!(
        out.status.success() && said.contains("the coordinator left the queue"),
        "{said}"
    );
}
