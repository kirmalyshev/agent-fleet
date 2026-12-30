//! `agent-fleet setup` on a tmux machine where something is there already: run again, after
//! `--remove`, beside a host. The other half is `setup_tmux.rs`.
//! `cargo test` runs one file after the other, and each test here is a whole fleet: in one file
//! they starve each other on a small runner.

#![cfg(unix)]

#[allow(dead_code)]
mod common;
#[allow(dead_code)]
mod setup_home;

use setup_home::{git, soon, tmux_machine};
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
        "has started nothing yet",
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
    // A model the person chose is said; `setup_tmux.rs` has the run with none chosen.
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

    // A second repository is named as the first was, though no line says that the host serves it.
    let two = home.at("two");
    std::fs::create_dir(&two).unwrap();
    git(&two, &["init", "-q"]);
    git(
        &two,
        &["remote", "add", "origin", "https://github.com/o/two.git"],
    );
    let two = two.to_string_lossy().into_owned();
    let (ok, said) = home.agent_fleet(&["setup", "--repo", "o/two", "--checkout", &two]);
    assert!(ok && said.contains("✓ connected o/two ("), "{said}");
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
    println!("--- T3 Code, second run\n{said}");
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
    // #2968: a host started, the fleet was taken away, and the next one is a new one.
    let first = home.since();
    assert_eq!(first["state"], "since", "{first}");
    let removed = home.remove_in_a_terminal();
    assert!(!removed.contains("still counts"), "{removed}");
    assert_eq!(home.since()["state"], "taken_away");
    let out = home.setup(&[]);
    let said = String::from_utf8_lossy(&out.stdout);
    assert!(
        out.status.success() && said.contains("started the host"),
        "{said}"
    );
    let second = home.since();
    assert_eq!(second["state"], "since", "{second}");
    assert!(second["time"].as_str() > first["time"].as_str());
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

/// The port `port` bound and not listening: taken between the choice and the hub's start.
fn hold(port: u16) -> std::os::fd::OwnedFd {
    use std::os::fd::{AsRawFd, FromRawFd};
    // SAFETY: a socket of this test's own.
    let fd = unsafe { libc::socket(libc::AF_INET, libc::SOCK_STREAM, 0) };
    assert!(fd >= 0);
    // SAFETY: it was just made, and nothing else owns it.
    let fd = unsafe { std::os::fd::OwnedFd::from_raw_fd(fd) };
    // SAFETY: a sockaddr_in of zeroes is one; bind reads `len` bytes of it.
    unsafe {
        let mut a: libc::sockaddr_in = std::mem::zeroed();
        a.sin_family = libc::AF_INET as _;
        a.sin_port = port.to_be();
        a.sin_addr.s_addr = u32::from_ne_bytes([127, 0, 0, 1]);
        let len = std::mem::size_of::<libc::sockaddr_in>() as libc::socklen_t;
        assert_eq!(libc::bind(fd.as_raw_fd(), (&raw const a).cast(), len), 0);
    }
    fd
}

/// #2773: the hub that cannot take its port is said at once, with a command that works as it is.
#[test]
fn a_taken_port_is_said_at_once_and_the_printed_command_works() {
    let Some(home) = tmux_machine() else { return };
    let _held = hold(home.port);
    let began = std::time::Instant::now();
    let out = home.setup(&[]);
    let said = String::from_utf8_lossy(&out.stdout);
    println!("{said}");
    assert!(began.elapsed().as_secs() < 30, "{:?}", began.elapsed());
    for part in [
        "the hub, which keeps the fleet's log, stopped as it started. Its last words:",
        "Address already in use",
        &format!("uses port {}. Use another port:", home.port),
    ] {
        assert!(said.contains(part), "no {part:?} in:\n{said}");
    }
    assert!(!said.contains("run `agent-fleet setup` again"), "{said}");
    let command = said
        .split_once("Use another port:\n")
        .unwrap()
        .1
        .lines()
        .next()
        .unwrap()
        .trim();
    assert_eq!(command.matches("--port").count(), 1, "{command}");
    let run = home
        .command("sh")
        .args(["-c", command])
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
        "{said}"
    );
}

/// The same for the hub and for the host: an error of another kind, with its own words.
#[test]
fn a_hub_or_a_host_that_stops_is_said_with_its_error() {
    for (in_the_way, name) in [
        ("data/hub.db", "the hub, which keeps the fleet's log,"),
        (
            "data/replica.db",
            "this computer's host, which starts the agents,",
        ),
    ] {
        let Some(home) = tmux_machine() else { return };
        std::fs::create_dir_all(home.at(in_the_way)).unwrap();
        let began = std::time::Instant::now();
        let out = home.setup(&[]);
        let said = String::from_utf8_lossy(&out.stdout);
        println!("{said}");
        assert!(began.elapsed().as_secs() < 40, "{:?}", began.elapsed());
        for part in [
            &format!("{name} stopped as it started. Its last words:"),
            "Error:",
            "Put right what it says",
            "Then run the same command again:",
        ] {
            assert!(said.contains(part), "no {part:?} in:\n{said}");
        }
    }
}

/// A hub that is only slow, with nothing running in its pane meanwhile, is waited for.
#[test]
fn a_shell_slow_to_run_the_hub_is_waited_for() {
    let Some(home) = tmux_machine() else { return };
    let fifo = home.at("h/never");
    let made = home.command("mkfifo").arg(&fifo).status().unwrap();
    assert!(made.success());
    // Only the first shell, the hub's: it waits 25 s with a builtin, past the wait for the
    // program to show.
    let rc = "if mkdir \"$HOME/slept\" 2>/dev/null; then read -t 25 -r _ <>\"$HOME/never\"; fi\n";
    std::fs::write(home.at("h/.bash_profile"), rc).unwrap();
    let out = home.setup(&[]);
    let said = String::from_utf8_lossy(&out.stdout);
    assert!(
        out.status.success() && said.contains("started the hub"),
        "{said}"
    );
    assert!(home.at("h/slept").is_dir(), "the shell never waited");
}

/// A port already listened on is found before the start. Another is offered only where it moves
/// all of the fleet: a host that runs stays on the old one.
#[test]
fn a_port_in_use_is_not_left_where_a_host_still_runs_on_it() {
    let Some(home) = tmux_machine() else { return };
    let held = std::net::TcpListener::bind(("127.0.0.1", home.port)).unwrap();
    let out = home.setup(&[]);
    let said = String::from_utf8_lossy(&out.stdout);
    let offer = format!("uses port {}. Use another port:", home.port);
    assert!(said.contains(&offer), "{said}");
    drop(held);

    let out = home.setup(&[]);
    assert!(out.status.success(), "{out:?}");
    let closed = home
        .command("tmux")
        .args(["kill-window", "-t", "fleet:fleet hub"])
        .status()
        .unwrap();
    assert!(closed.success());
    let held = soon("the port free again", || {
        std::net::TcpListener::bind(("127.0.0.1", home.port)).ok()
    });
    // It hangs up at once: one that says nothing keeps every ask of the hub waiting out its limit.
    std::thread::spawn(move || held.incoming().for_each(drop));
    let out = home.setup(&[]);
    let said = String::from_utf8_lossy(&out.stdout);
    println!("{said}");
    let end = format!("uses port {}. End that program.", home.port);
    let other = "something else answers at http://127.0.0.1";
    for part in [other, &end, "Then run the same command again:"] {
        assert!(said.contains(part), "no {part:?} in:\n{said}");
    }
    assert!(!said.contains("Use another port"), "{said}");
}

/// What `setup` writes or starts from: the files of the data and settings folders, the panes.
fn written(home: &setup_home::Home) -> Vec<(String, String)> {
    let read = |at: &str| {
        let text = std::fs::read_to_string(home.at(at)).unwrap_or_default();
        (at.to_string(), text)
    };
    let mut all: Vec<_> = ["data/hub", "data/setup.json", "cfg/fleet.toml"]
        .into_iter()
        .map(read)
        .collect();
    let windows = home
        .command("tmux")
        .args(["list-windows", "-a", "-F", "#{window_id} #{window_name}"])
        .output()
        .unwrap();
    all.push((
        "windows".into(),
        String::from_utf8_lossy(&windows.stdout).into_owned(),
    ));
    all
}

/// #2780: the hub is gone and the host runs on, on the old port. `setup --port <new>` must not
/// move the hub away from it: no host would ever ask the new one for anything.
#[test]
fn another_port_is_refused_while_the_host_still_talks_to_the_old_one() {
    let Some(mut home) = tmux_machine() else {
        return;
    };
    let out = home.setup(&[]);
    assert!(out.status.success(), "{out:?}");
    let old = home.port;
    let new = std::iter::repeat_with(setup_home::free_port)
        .find(|p| *p != old)
        .unwrap();
    let refused = |home: &setup_home::Home, parts: &[&str]| {
        let before = written(home);
        let out = home.setup(&[]);
        let said = String::from_utf8_lossy(&out.stdout);
        println!("{said}");
        assert!(!out.status.success(), "green:\n{said}");
        for part in ["setup stopped and changed nothing."].iter().chain(parts) {
            assert!(said.contains(part), "no {part:?} in:\n{said}");
        }
        assert_eq!(written(home), before);
    };

    // The old hub still runs: no second one on its log.
    home.port = new;
    refused(
        &home,
        &[
            "It keeps that hub until it is started again.",
            "That hub runs.",
            &format!("setup --port {old}"),
        ],
    );

    let closed = home
        .command("tmux")
        .args(["kill-window", "-t", "fleet:fleet hub"])
        .status()
        .unwrap();
    assert!(closed.success());
    soon("the old port free", || {
        std::net::TcpListener::bind(("127.0.0.1", old))
            .ok()
            .map(drop)
    });
    let moved = format!(
        "Or move the fleet to port {new}. End the host first: press ctrl-c where it runs (if setup \
         started it, in the pane `fleet host`). Then run:\n  agent-fleet setup --port {new}"
    );
    refused(
        &home,
        &[
            &moved,
            "Start that hub again:",
            &format!("uses the hub at http://127.0.0.1:{old}"),
            &format!("setup --port {old}"),
        ],
    );

    // One run of the fault leaves the hub file on the new port: a plain `setup` sees it too.
    std::fs::write(home.at("data/hub"), format!("http://127.0.0.1:{new}\n")).unwrap();
    let before = written(&home);
    let (ok, said) = home.agent_fleet(&["setup", "--program", "claude"]);
    assert!(!ok && said.contains("Start that hub again:"), "{said}");
    assert_eq!(written(&home), before);

    // With the second hub of that run up as well, the stop says to end it first.
    let tmux = |home: &setup_home::Home, args: &[&str]| {
        assert!(home.command("tmux").args(args).status().unwrap().success());
    };
    let line = format!(
        "'{}' hub --listen 127.0.0.1:{new}",
        env!("CARGO_BIN_EXE_agent-fleet")
    );
    tmux(&home, &["new-window", "-d", "-t", "fleet:", "-n", "second"]);
    tmux(&home, &["send-keys", "-t", "fleet:second", &line, "Enter"]);
    soon("the second hub", || {
        std::net::TcpStream::connect(("127.0.0.1", new))
            .ok()
            .map(drop)
    });
    home.port = old;
    let second = format!("Another hub of this fleet runs at http://127.0.0.1:{new}. End it first");
    refused(&home, &[&second, &format!("setup --port {old}")]);
    tmux(&home, &["send-keys", "-t", "fleet:second", "C-c"]);
    soon("the new port free", || {
        std::net::TcpListener::bind(("127.0.0.1", new))
            .ok()
            .map(drop)
    });

    // What the stop says to run brings the hub back to the host.
    let out = home.setup(&[]);
    let said = String::from_utf8_lossy(&out.stdout);
    assert!(
        out.status.success() && said.contains("the coordinator is up"),
        "{said}"
    );
}

/// #2780: a host that was just ended, its report still fresh, is not said to run.
#[test]
fn a_host_just_ended_is_not_said_to_run() {
    let Some(mut home) = tmux_machine() else {
        return;
    };
    let out = home.setup(&[]);
    assert!(out.status.success(), "{out:?}");
    home.kill_the_host();
    home.port = std::iter::repeat_with(setup_home::free_port)
        .find(|p| *p != home.port)
        .unwrap();
    let out = home.setup(&[]);
    let said = String::from_utf8_lossy(&out.stdout);
    assert!(
        !out.status.success() && said.contains("This run would start a second one beside it."),
        "{said}"
    );
    assert!(!said.contains("runs on this computer"), "{said}");
}

/// #2968: a host that finds no line and cannot write one does not start, so `setup` says it first,
/// with the way out, and starts nothing.
#[test]
fn a_full_disk_stops_setup_before_anything_starts() {
    if !std::path::Path::new("/dev/full").exists() {
        return;
    }
    let Some(home) = tmux_machine() else { return };
    let tmp = home.since_file().with_extension("json.tmp");
    std::fs::create_dir_all(tmp.parent().unwrap()).unwrap();
    std::os::unix::fs::symlink("/dev/full", tmp).unwrap();
    let out = home.setup(&[]);
    let said = String::from_utf8_lossy(&[out.stdout, out.stderr].concat()).into_owned();
    assert!(!out.status.success(), "{said}");
    for part in ["fleet-since.json", "free some space on that disk"] {
        assert!(said.contains(part), "no {part:?} in:\n{said}");
    }
    assert!(!said.contains("started the"), "{said}");
    assert_eq!(home.sessions(), None);
    assert!(!home.at("data/hub.db").exists());
}
