//! `agent-fleet setup` for a project on a GitLab of its own (#2141): the whole run, against a
//! stand-in server, typed in a terminal and without one.

#![cfg(unix)]

#[allow(dead_code)]
mod common;
#[allow(dead_code)]
mod setup_home;

use std::io::{BufRead, BufReader, Write};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use setup_home::{
    Home, free_port, git, hold_port, holders, lock_opened, lock_port, open_lock, soon, tmux_machine,
};

/// A GitLab that signs anybody in, until `refuses` is set. Its project's address.
fn gitlab(refuses: Arc<AtomicBool>) -> String {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/team/app", listener.local_addr().unwrap());
    std::thread::spawn(move || {
        for mut c in listener.incoming().flatten() {
            let mut lines = BufReader::new(c.try_clone().unwrap()).lines();
            let first = lines.next().and_then(Result::ok).unwrap_or_default();
            for _ in lines.map_while(Result::ok).take_while(|l| !l.is_empty()) {}
            let at = first.split(' ').nth(1).unwrap_or_default();
            let (status, body) = if refuses.load(Ordering::Relaxed) {
                ("401 Unauthorized", "{}")
            } else if at == "/api/v4/user" {
                ("200 OK", r#"{"username":"robot"}"#)
            } else if at.ends_with("/branches/main") {
                ("200 OK", r#"{"can_push":true}"#)
            } else if at.starts_with("/api/v4/projects/team%2Fapp") {
                ("200 OK", r#"{"default_branch":"main"}"#)
            } else {
                ("404 Not Found", "{}")
            };
            let _ = write!(
                c,
                "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
        }
    });
    url
}

/// The tmux machine of the other tests, its checkout's `origin` on the stand-in.
fn machine(url: &str) -> Option<Home> {
    let home = tmux_machine()?;
    let origin = format!("{url}.git");
    git(&home.at("repo"), &["remote", "set-url", "origin", &origin]);
    Some(home)
}

fn said(out: std::process::Output) -> (bool, String) {
    let all = [out.stdout, out.stderr].concat();
    (
        out.status.success(),
        String::from_utf8_lossy(&all).into_owned(),
    )
}

#[test]
fn with_no_terminal_setup_stops_once_for_the_server_and_then_says_what_it_lacks() {
    let refuses = Arc::new(AtomicBool::new(false));
    let url = gitlab(refuses.clone());
    let Some(home) = machine(&url) else { return };

    let (ok, stop) = said(home.setup(&[]));
    assert!(!ok && stop.contains("Where is the project kept?"), "{stop}");
    assert!(
        stop.contains(&url) && stop.contains("add: --forge none"),
        "{stop}"
    );
    assert!(
        !stop.contains("gh auth") && !stop.contains("started the hub"),
        "{stop}"
    );

    let server = ["--forge", "gitlab", "--url", &url];
    let (ok, first) = said(home.setup(&server));
    assert!(ok && first.contains("the coordinator is up"), "{first}");
    for part in [
        "! The fleet has no token for 127.0.0.1:",
        "open or review merge requests there",
        "set -C; read",
        "as a Maintainer of the project",
        "Your fleet does not merge in this project yet",
        "under Jobs",
        "--required-job <name>",
    ] {
        // The lines are wrapped wherever a width falls.
        let flat = first.split_whitespace().collect::<Vec<_>>().join(" ");
        assert!(flat.contains(part), "no {part:?} in:\n{first}");
    }

    let port = url.split(':').nth(2).unwrap().split('/').next().unwrap();
    let file = home.at(&format!("cfg/tokens/127.0.0.1@{port}+team+app"));
    std::fs::write(&file, "glpat-s3cret").unwrap();
    let alone = std::os::unix::fs::PermissionsExt::from_mode(0o600);
    std::fs::set_permissions(&file, alone).unwrap();

    refuses.store(true, Ordering::Relaxed);
    let (ok, refused) = said(home.setup(&[]));
    assert!(
        ok && refused.contains("does not accept the token in"),
        "{refused}"
    );
    // The line writes over the refused token.
    assert!(refused.contains("umask 077; read"), "{refused}");
    assert!(!refused.contains("glpat-s3cret"), "{refused}");

    refuses.store(false, Ordering::Relaxed);
    let (ok, taken) = said(home.setup(&[]));
    assert!(ok && !taken.contains("token"), "{taken}");
    assert!(taken.contains("does not merge"), "{taken}");

    // The command it printed, with a name.
    let repo = home.at("repo").canonicalize().unwrap();
    let (ok, added) = home.agent_fleet(&[
        "repo",
        "add",
        "team/app",
        &repo.to_string_lossy(),
        "--forge",
        "gitlab",
        "--url",
        &url,
        "--required-job",
        "check",
    ]);
    assert!(ok, "{added}");
    let written = std::fs::read_to_string(home.at("cfg/fleet.toml")).unwrap();
    assert!(written.contains("required_jobs = [\"check\"]"), "{written}");
    let (ok, done) = said(home.setup(&[]));
    assert!(ok && !done.contains("does not merge"), "{done}");
}

#[test]
fn a_person_at_a_terminal_is_asked_where_the_project_is_kept() {
    let url = gitlab(Arc::default());
    let Some(home) = machine(&url) else { return };
    let new = [
        "new-session",
        "-d",
        "-s",
        "person",
        "-x",
        "200",
        "-y",
        "2000",
    ];
    home.tmux_of_a_person(&[&new[..], &["/bin/bash", "--norc"]].concat());
    let screen = || home.tmux_of_a_person(&["capture-pane", "-p", "-J", "-t", "person"]);
    let type_ = |line: &str| {
        home.tmux_of_a_person(&["send-keys", "-t", "person", "-l", line]);
        home.tmux_of_a_person(&["send-keys", "-t", "person", "Enter"]);
    };
    let shows = |what: &str| {
        soon(what, || Some(screen()).filter(|s| s.contains(what)));
    };
    let bin = env!("CARGO_BIN_EXE_agent-fleet");
    type_(&format!(
        "cd '{}' && '{bin}' setup --program claude --session fleet --port {} \
         --agreed work-without-asking; echo ended-$?",
        home.at("repo").display(),
        home.port
    ));
    shows("Which repository (owner/repo) [team/app]:");
    type_("");
    shows("Type one of the three:");
    type_("gitlab");
    shows("Its address on that server");
    type_("");
    // The last question, with its default.
    shows("Who says yes to merging a change");
    type_("");
    shows("\nended-0");
    let said = screen();
    assert!(said.contains("The fleet has no token for"), "{said}");
    // Enter at the merge question is "ask", and the end of the run says so.
    assert!(said.contains("the fleet asks you every time"), "{said}");
}

/// The other test program of the next test: it holds a port until it is ended.
#[test]
#[ignore = "the next test starts it"]
fn holds_a_port_for_another_program() {
    let Ok(locks) = std::env::var("TEST_PORT_LOCKS") else {
        return;
    };
    let number = std::env::var("TEST_PORT").unwrap().parse().unwrap();
    let _port = lock_port(locks.as_ref(), number).unwrap();
    std::fs::write(std::path::Path::new(&locks).join("held"), "").unwrap();
    std::thread::sleep(std::time::Duration::from_secs(300));
}

/// #2773: two tests are never given the same port, also of two programs; one that died holds none.
#[test]
fn a_port_is_one_tests_alone_until_it_ends() {
    let dir = tempfile::tempdir().unwrap();
    let locks = dir.path().join("locks");
    // Held for real too, so that no test beside this one listens there.
    let (one, two) = (free_port(), free_port());
    assert_ne!(one.number, two.number);

    let mut other = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "holds_a_port_for_another_program", "--ignored"])
        .env("TEST_PORT_LOCKS", &locks)
        .env("TEST_PORT", one.number.to_string())
        .stdout(std::process::Stdio::null())
        .spawn()
        .unwrap();
    soon("held", || locks.join("held").exists().then_some(()));
    assert!(lock_port(&locks, one.number).is_none(), "the other has it");
    let mine = lock_port(&locks, two.number).unwrap();
    assert!(
        lock_port(&locks, two.number).is_none(),
        "in one program too"
    );
    drop(mine);
    assert!(!locks.join(two.number.to_string()).exists(), "left behind");
    assert!(lock_port(&locks, two.number).is_some());

    other.kill().unwrap();
    other.wait().unwrap();
    assert!(lock_port(&locks, one.number).is_some(), "it is dead");

    // One that a program listens on is not given out, and its holder is named.
    // A program that another thread starts may still have a copy of the listener of `free_port`.
    let _listens = soon("the port free", || {
        std::net::TcpListener::bind(("127.0.0.1", two.number)).ok()
    });
    assert!(lock_port(&locks, two.number).is_some(), "no test holds it");
    assert!(hold_port(&locks, two.number).is_none());
    if std::path::Path::new("/proc/self/cmdline").exists() {
        let me = std::process::id();
        let said = holders(&format!("users:((\"x\",pid={me},fd=9))"));
        assert!(said.contains(&format!("pid {me}: ")), "{said}");
        assert_eq!(said.lines().count(), 2, "{said}");
    }
}

/// A test opens the lock's file, its holder removes it, and a third makes it anew and holds it: the
/// first gets no port and leaves the third's file where it is.
#[test]
fn a_lock_whose_file_was_removed_meanwhile_holds_nothing_and_removes_nothing() {
    let dir = tempfile::tempdir().unwrap();
    // Held for real too, so that no test beside this one listens there.
    let port = free_port();
    let file = dir.path().join(port.number.to_string());
    let opened = open_lock(&file);
    std::fs::remove_file(&file).unwrap();
    let third = lock_port(dir.path(), port.number).unwrap();
    assert!(lock_opened(file.clone(), opened, port.number).is_none());
    assert!(file.exists(), "the third's file is gone");
    assert!(lock_port(dir.path(), port.number).is_none());
    drop(third);
    assert!(!file.exists());
}
