//! `agent-fleet setup` on a tmux machine, to a coordinator that is up, and whose it is.
//! The other half is `setup_tmux_again.rs`.
//! `cargo test` runs one file after the other, and each test here is a whole fleet: in one file
//! they starve each other on a small runner.

#![cfg(unix)]

#[allow(dead_code)]
mod common;
#[allow(dead_code)]
mod setup_home;

use setup_home::{Home, git, soon, tmux_machine};
use std::io::{BufRead, BufReader};
use std::process::Stdio;

#[test]
fn another_session_than_fleet_toml_names_is_refused_before_anything_starts() {
    let Some(home) = tmux_machine() else { return };
    let file = home.at("cfg/fleet.toml");
    let written = std::fs::read_to_string(&file).unwrap();
    let named = format!("session = \"y\"\n{written}");
    std::fs::write(&file, &named).unwrap();

    let out = home.setup(&["--session", "x"]);
    let said = String::from_utf8_lossy(&out.stdout);
    assert!(!out.status.success(), "{said}");
    for part in ["`--session x`", "names the session `y`", "session = \"x\""] {
        assert!(said.contains(part), "no {part:?} in:\n{said}");
    }
    assert_eq!(std::fs::read_to_string(&file).unwrap(), named);
    assert!(!said.contains("started"), "{said}");
}

/// #2379: `--remove` takes the coordinator that setup started, and tmux ends its server.
#[test]
fn setup_on_tmux_ends_with_a_coordinator_up_and_remove_takes_it() {
    let Some(home) = tmux_machine() else { return };
    // A GitHub that knows `o/r`, whose branch requires no check.
    common::write_script(
        &home.at("bin/gh"),
        "#!/bin/sh\ncase \"$*\" in\n\
         *fleet.toml*) echo 'gh: Not Found (HTTP 404)' >&2; exit 1 ;;\n\
         *default_branch*) echo main ;;\n\
         *repos/o/r/branches/main) echo '{\"protected\":false}' ;;\n\
         *) echo '[]' ;;\nesac\n",
    );
    let file = home.at("cfg/fleet.toml");
    let out = home.setup(&[]);
    let said = String::from_utf8_lossy(&out.stdout);
    assert!(
        out.status.success() && said.contains("the coordinator is up"),
        "{said}\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
    // What a person needs not know stays off the screen: `setup --guide` has it for their agent.
    for line in [
        "the coordinator runs on",
        "switched off",
        "own rules",
        "the host serves",
    ] {
        assert!(!said.contains(line), "{line:?} in:\n{said}");
    }
    // By this process `setup --merges` knows a coordinator that has no name in its environment.
    let made = std::fs::read_to_string(home.at("data/setup.json")).unwrap();
    let made: serde_json::Value = serde_json::from_str(&made).unwrap();
    let panes = made["panes"].as_array().unwrap();
    let coordinator = panes.iter().find(|p| p["role"] == "coordinator").unwrap();
    assert!(coordinator["program"]["pid"].is_u64(), "{made}");
    // #2823: what a new fleet is told once, and that nothing could merge.
    let rules = home.at("cfg/rules.md");
    let once = ["Want ideas for your project? Ask the coordinator."];
    for line in &once {
        assert!(said.contains(line), "no {line:?} in:\n{said}");
    }
    assert!(rules.is_file());
    let talk = "signed in.\nTalk to the coordinator there, in the tab Panes.\n";
    assert!(said.contains(talk), "{said}");
    let board = format!("http://127.0.0.1:{}/#", home.port);
    let opened = home.opened();
    assert!(
        opened.len() == 1 && opened[0].starts_with(&board),
        "{opened:?}"
    );
    let unproven = "  ! o/r requires no checks on GitHub and has no gate of its own";
    assert!(said.contains(unproven), "{said}");
    let written = std::fs::read_to_string(&file).unwrap();
    assert!(written.starts_with("session = \"fleet\"\n"), "{written}");

    let (ok, checked) = home.agent_fleet(&["setup", "--check"]);
    assert!(ok && !checked.contains("its lead"), "{checked}");

    // #2151: with no yes there is no test; with it, a coordinator that does nothing is said.
    let (ok, said) = home.agent_fleet(&["setup", "--program", "claude", "--test"]);
    assert!(ok && said.contains("not tested:"), "{said}");
    assert!(said.contains(talk), "not on a second run:\n{said}");
    assert_eq!(home.opened(), opened, "the board opens once");
    assert!(said.contains(unproven), "{said}");
    for line in &once {
        assert!(!said.contains(line), "said again: {line:?} in:\n{said}");
    }
    let test = [
        "setup",
        "--program",
        "claude",
        "--test",
        "--agreed",
        "test-task",
    ];
    let out = home
        .command(env!("CARGO_BIN_EXE_agent-fleet"))
        .args(test)
        .env("AGENT_FLEET_TEST_PROOF_WAIT_S", "3")
        .output()
        .unwrap();
    let said = String::from_utf8_lossy(&[out.stdout, out.stderr].concat()).into_owned();
    assert!(!out.status.success(), "{said}");
    assert!(
        said.contains("Now the test.") && said.contains("the test did not pass: the coordinator"),
        "{said}"
    );
    // The test comes last: what `setup` has to say otherwise was said before it.
    let before = said.split("Now the test.").next().unwrap_or_default();
    for line in ["The board", "Workers run without asking", "After a restart"] {
        assert!(
            before.contains(line),
            "no {line:?} before the test in:\n{said}"
        );
    }

    let said = home.remove_in_a_terminal();
    assert!(!said.contains("left "), "{said}");
    // #1901: the host said the coordinator down before its own pane was closed.
    let (ok, ps) = home.agent_fleet(&["ps"]);
    assert!(ok && !ps.contains("/fleet/coordinator"), "{ps}");
    soon("the server's end", || {
        home.sessions().is_none().then_some(())
    });
}

/// #1901: a host that is slow to say the coordinator's end is waited for, and the person hears so.
#[test]
fn remove_waits_for_a_slow_host_to_say_that_the_coordinator_ended() {
    let Some(home) = tmux_machine() else { return };
    let out = home.setup(&[]);
    assert!(out.status.success(), "{out:?}");
    home.stop_the_host();
    let said = std::thread::scope(|scope| {
        let removed = scope.spawn(|| home.remove_in_a_terminal());
        // It goes on only once the wait is said, or is over: no sooner on a slow machine.
        soon("the wait", || {
            let screen = home.tmux_of_a_person(&["capture-pane", "-p", "-J", "-t", "person"]);
            let waits = "waiting up to 300 s for the host to confirm that the coordinator ended";
            let over = "closed the host's pane";
            (screen.contains(waits) || screen.contains(over)).then_some(())
        });
        // It is gone where `--remove` did not wait for it.
        if home.at("data/setup.json").exists() {
            home.let_the_host_go_on();
        }
        removed.join().unwrap()
    });
    let (ok, ps) = home.agent_fleet(&["ps"]);
    assert!(ok && !ps.contains("/fleet/coordinator"), "{said}\n{ps}");
    assert!(said.contains("waiting up to 300 s for the host"), "{said}");
    assert!(!said.contains("did not confirm"), "{said}");
}

/// #2151: with no terminal `--remove` says which coordinator it would close, and closes
/// nothing: one that `setup` started, and one a person started by hand as `/me`.
#[test]
fn remove_says_which_coordinator_it_would_close() {
    let Some(home) = tmux_machine() else { return };
    let out = home.setup(&[]);
    assert!(out.status.success(), "{out:?}");
    let said = String::from_utf8_lossy(&out.stdout);
    let id = said
        .split("the coordinator is up (")
        .nth(1)
        .and_then(|rest| rest.split(')').next())
        .unwrap_or_else(|| panic!("{said}"))
        .to_string();
    let which = || {
        let (ok, said) = home.agent_fleet(&["setup", "--remove"]);
        assert!(!ok && said.contains("nothing"), "{said}");
        said
    };
    let own = which();
    for part in [
        &format!("The coordinator: {id}"),
        "in window `coordinator` (`tmux -L agent-fleet-default attach -t fleet`)",
        "running since 2",
        "setup started it",
    ] {
        assert!(own.contains(part), "no {part:?} in:\n{own}");
    }

    // One that a person started by hand as `/me`, which a later `setup` writes down.
    let closed = home
        .command("tmux")
        .args(["kill-window", "-t", "fleet:coordinator"])
        .output()
        .unwrap();
    assert!(closed.status.success(), "{closed:?}");
    soon("it is gone", || {
        (!home.agent_fleet(&["ps"]).1.contains(&id)).then_some(())
    });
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
    ]);
    assert!(ok, "{said}");
    let out = home.setup(&[]);
    assert!(out.status.success(), "{out:?}");
    let other = which();
    assert!(
        other.contains("by setup or by hand: which of the two is not recorded"),
        "{other}"
    );
    assert!(
        other.contains(" UTC, ") && other.contains(" ago\n"),
        "{other}"
    );
    assert!(!other.contains("setup started it"), "{other}");
}

/// The host's last report is a moment old, of this very build, and its lock is free: it is
/// gone, and `setup` starts one with no wait.
#[test]
fn setup_starts_a_host_at_once_for_one_that_is_gone() {
    let Some(home) = tmux_machine() else { return };
    let out = home.setup(&[]);
    assert!(out.status.success(), "{out:?}");
    home.kill_the_host();

    let out = home.setup(&[]);
    let said = String::from_utf8_lossy(&out.stdout);
    assert!(
        out.status.success() && said.contains("started the host"),
        "{said}"
    );
    assert!(!said.contains("for its next report"), "{said}");
}

/// The record is made also by a later run that finds the coordinator up.
#[test]
fn a_coordinator_with_no_record_is_left_until_a_later_setup_writes_it_down() {
    let Some(home) = tmux_machine() else { return };
    let out = home.setup(&[]);
    assert!(out.status.success(), "{out:?}");
    let file = home.at("data/setup.json");
    let mut made: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
    let panes = made["panes"].as_array_mut().unwrap();
    panes.retain(|p| p["role"] != "coordinator");
    std::fs::write(&file, made.to_string()).unwrap();

    let (ok, said) = home.agent_fleet(&["setup", "--remove"]);
    assert!(!ok, "{said}");
    for part in [
        "nothing was taken away",
        "tmux -L agent-fleet-default attach -t fleet",
        "`/exit`",
    ] {
        assert!(said.contains(part), "no {part:?} in:\n{said}");
    }
    assert!(!said.contains("retire"), "{said}");
    assert_eq!(home.ends_when_empty(), "off", "a refusal changes nothing");

    let out = home.setup(&[]);
    assert!(out.status.success(), "{out:?}");
    let said = home.remove_in_a_terminal();
    assert!(said.contains("closed the coordinator's pane"), "{said}");
}

/// A coordinator that another agent than this fleet's `/me` asked for is not setup's, as one of
/// a fleet set up by 0.1.3 is in no record: the refusal says a way that gets through, and never
/// `retire`, which refuses a coordinator.
#[test]
fn a_coordinator_somebody_else_asked_for_is_not_taken() {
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
    soon("it is gone", || {
        (!home.agent_fleet(&["ps"]).1.contains(&id)).then_some(())
    });
    // The host is held still: `setup` runs between the other's request and the coordinator's first
    // report, when it must neither ask for a second one nor take that one for its own.
    tmux(&["send-keys", "-t", "fleet:host", "C-z"]);
    let other = id.replace("/coordinator", "/somebody");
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
        &other,
        "--no-wait",
    ]);
    assert!(ok, "{said}");
    let record = || std::fs::read_to_string(home.at("data/setup.json")).unwrap();
    let before = record();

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
    assert_eq!(record(), before, "its window was written down");
    let state: serde_json::Value =
        serde_json::from_str(&home.agent_fleet(&["state", "--json"]).1).unwrap();
    let asked = state["spawns"].as_object().unwrap().values();
    let asked = asked.filter(|s| s["request"]["agent"] == id.as_str());
    assert_eq!(asked.count(), 2, "setup asked for one beside the other's");
    let (ok, said) = home.agent_fleet(&["setup", "--remove"]);
    assert!(!ok, "{said}");
    assert!(said.contains(&id), "{said}");
    for part in [
        "nothing was taken away",
        "tmux -L agent-fleet-default attach -t fleet",
        "`/exit`",
    ] {
        assert!(said.contains(part), "no {part:?} in:\n{said}");
    }
    let windows = tmux(&["list-windows", "-a", "-F", "#{window_name}"]);
    assert_eq!(windows.matches("coordinator").count(), 1, "{windows}");
    assert!(!said.contains("retire"), "{said}");
    assert_eq!(home.ends_when_empty(), "off", "a refusal changes nothing");

    for keys in [&["-l", "/exit"][..], &["Enter"]] {
        let sent = home
            .command("tmux")
            .args(["send-keys", "-t", "fleet:coordinator"])
            .args(keys)
            .output()
            .unwrap();
        assert!(sent.status.success(), "{sent:?}");
    }
    soon("gone from ps", || {
        let (ok, ps) = home.agent_fleet(&["ps"]);
        (ok && !ps.contains("/fleet/coordinator")).then_some(())
    });
    let (ok, said) = home.agent_fleet(&["setup", "--remove"]);
    assert!(ok && said.contains("Kept: the settings"), "{said}");
    // The window it ran in is not in the record, so it stays, and the command for it is said.
    let command = said
        .split('`')
        .find(|c| c.starts_with("tmux -S ") && c.contains("kill-window"))
        .unwrap_or_else(|| panic!("no command in:\n{said}"));
    let ran = home.command("sh").args(["-c", command]).output().unwrap();
    assert!(ran.status.success(), "{command}: {ran:?}");
    soon("the server's end", || {
        home.sessions().is_none().then_some(())
    });
}

/// A host over its spawn limit queues the coordinator: `setup` says so with the host's reason,
/// names no window to look at, and a second run asks for no second one.
#[test]
fn a_coordinator_queued_for_the_hosts_limit_is_said_with_its_reason() {
    let Some(mut home) = tmux_machine() else {
        return;
    };
    home.env.push(("AGENT_FLEET_TEST_ROLE_WAIT_S", "5"));
    home.limit_load("0.000001");
    let trusted = serde_json::json!({ "projects": {
        two_repositories(&home).to_string_lossy(): { "hasTrustDialogAccepted": true },
        home.at("repo").canonicalize().unwrap().to_string_lossy(): { "hasTrustDialogAccepted": true }
    }, "hasCompletedOnboarding": true});
    std::fs::write(home.at("h/.claude.json"), trusted.to_string()).unwrap();
    // A run about another repository finds the request that waits, too, and asks no second.
    for more in [&[][..], &[], &["--repo", "o/two"]] {
        let out = home.setup(more);
        let said = String::from_utf8_lossy(&out.stdout);
        assert!(!out.status.success(), "{said}");
        assert!(
            said.contains("the coordinator is not started yet: ") && said.contains("load"),
            "{said}"
        );
        assert!(!said.contains("look at its pane"), "{said}");
    }
    let state: serde_json::Value =
        serde_json::from_str(&home.agent_fleet(&["state", "--json"]).1).unwrap();
    assert_eq!(state["queued"].as_object().unwrap().len(), 1, "{state}");
    assert!(state["spawns"].as_object().unwrap().is_empty(), "{state}");
}

/// #2151: the lines after the yes that depend on what the person chose or has.
#[test]
fn setup_says_a_chosen_model_each_repository_and_where_to_talk() {
    let Some(mut home) = tmux_machine() else {
        return;
    };
    // `setup` looks for the host's report for as long as it waits at all, however slow the machine.
    let look = "AGENT_FLEET_TEST_REPORT_LOOK_S";
    home.env.push((look, "300"));
    // A model the person chose is said.
    let file = home.at("cfg/fleet.toml");
    let machine = std::fs::read_to_string(&file).unwrap();
    std::fs::write(
        &file,
        format!("{machine}\n[coordinator]\nmodel = \"opus\"\n"),
    )
    .unwrap();
    let out = home.setup(&[]);
    let said = String::from_utf8_lossy(&out.stdout);
    assert!(out.status.success(), "{out:?}");
    assert!(
        said.contains("the coordinator runs on the model `opus`"),
        "{said}"
    );
    assert!(said.contains("✓ connected o/r ("), "{said}");
    // The host started with it, and so reports it within the look.
    let waits = "host to report";
    assert!(!said.contains(waits), "{said}");

    // A second repository is named as the first was, though no line says that the host serves it.
    let two = home.at("two");
    std::fs::create_dir(&two).unwrap();
    git(&two, &["init", "-q"]);
    git(
        &two,
        &["remote", "add", "origin", "https://github.com/o/two.git"],
    );
    let two = two.to_string_lossy().into_owned();
    let connect = ["setup", "--repo", "o/two", "--checkout", &two];
    // A host that runs reports a new repository only with its next heartbeat, and the run says that
    // it waits. The host is held still, so that no heartbeat comes before the line, where this run
    // is ended.
    home.stop_the_host();
    let mut run = home
        .command(env!("CARGO_BIN_EXE_agent-fleet"))
        .args(connect)
        .env(look, "0")
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    home.watch.process(run.id());
    let mut said = String::new();
    for line in BufReader::new(run.stdout.take().unwrap()).lines() {
        said += &(line.unwrap() + "\n");
        if said.contains(waits) {
            break;
        }
    }
    run.kill().unwrap();
    run.wait().unwrap();
    let line = "  … waiting for this computer's host to report o/two, up to a minute\n";
    assert!(said.ends_with(line), "{said}");
    assert!(said.contains("✓ connected o/two ("), "{said}");

    // One that starts reports what it has within the look: nothing to say.
    home.kill_the_host();
    let (ok, said) = home.agent_fleet(&connect);
    assert!(ok && !said.contains(waits), "{said}");
    let talk = "Talk to the coordinator there, in the tab Panes.";
    assert!(said.contains(talk), "{said}");

    // Its coordinator is a chat in T3 Code: that is where the person talks to it, not in Panes.
    let seat = home.at("data/coordinator-seat.json");
    let seated = serde_json::json!({
        "version": 1, "attempt": "a", "state": "seated", "session": "fleet", "program": "claude",
        "url": "http://127.0.0.1:9", "token_file": home.at("none"), "thread": "t"
    });
    std::fs::write(&seat, seated.to_string()).unwrap();
    let (ok, said) = home.agent_fleet(&["setup"]);
    std::fs::remove_file(&seat).unwrap();
    assert!(ok && said.contains("is the chat \"coordinator\""), "{said}");
    assert!(!said.contains(talk), "{said}");
}

/// Connects `o/r` and `o/two` before any setup. The second's checkout, which claude does not trust.
fn two_repositories(home: &Home) -> std::path::PathBuf {
    let two = home.at("two");
    std::fs::create_dir(&two).unwrap();
    git(&two, &["init", "-q"]);
    let origin = "https://github.com/o/two.git";
    git(&two, &["remote", "add", "origin", origin]);
    for (slug, checkout) in [("o/r", &home.at("repo")), ("o/two", &two)] {
        let (ok, said) = home.agent_fleet(&["repo", "add", slug, &checkout.to_string_lossy()]);
        assert!(ok, "{said}");
    }
    two.canonicalize().unwrap()
}

/// `--repo` with one that is connected already: the run is about that one, not about the first.
#[test]
fn setup_goes_by_the_connected_repository_that_was_asked_for() {
    let Some(home) = tmux_machine() else { return };
    let two = two_repositories(&home);

    // The folder claude is to trust is that repository's, where the coordinator starts.
    let out = home.setup(&["--repo", "o/two"]);
    let said = String::from_utf8_lossy(&out.stdout);
    let folder = two.display().to_string();
    assert!(!out.status.success(), "{said}");
    assert!(said.contains(&format!("cd {folder}")), "{said}");
    let trusted = serde_json::json!({ "projects": {
        folder: { "hasTrustDialogAccepted": true }
    }, "hasCompletedOnboarding": true});
    std::fs::write(home.at("h/.claude.json"), trusted.to_string()).unwrap();

    let out = home.setup(&["--repo", "o/two"]);
    let said = String::from_utf8_lossy(&out.stdout);
    assert!(
        out.status.success() && said.contains("✓ o/two is connected\n"),
        "{said}"
    );
    assert!(!said.contains("o/r"), "{said}");
    let state: serde_json::Value =
        serde_json::from_str(&home.agent_fleet(&["state", "--json"]).1).unwrap();
    let spawns = state["spawns"].as_object().unwrap();
    assert_eq!(spawns.len(), 1);
    assert_eq!(spawns.values().next().unwrap()["request"]["repo"], "o/two");

    // With none asked for it is the first, as ever.
    let (ok, said) = home.agent_fleet(&["setup"]);
    assert!(ok && said.contains("✓ o/r is connected\n"), "{said}");
}
