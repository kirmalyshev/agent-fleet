//! The watcher of `tests/common` itself.
#![cfg(unix)]

#[path = "common/watch.rs"]
mod watch;

use std::path::PathBuf;
use std::process::Command;
use std::time::{Duration, Instant};

use watch::Watch;

/// Set in the program that the test below runs and stops: the folder its watcher gets.
const FOLDER: &str = "AGENT_FLEET_TEST_WATCHED_FOLDER";

fn wait_for(what: &str, mut done: impl FnMut() -> bool) {
    let until = Instant::now() + Duration::from_secs(30);
    while !done() {
        assert!(Instant::now() < until, "{what}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// `root` and every process under it, by parent.
fn tree(root: u32) -> Vec<u32> {
    let out = Command::new("ps")
        .args(["-A", "-o", "pid=,ppid="])
        .output()
        .unwrap();
    let all: Vec<(u32, u32)> = String::from_utf8(out.stdout)
        .unwrap()
        .lines()
        .filter_map(|line| {
            let mut n = line.split_whitespace().map(|n| n.parse().ok());
            Some((n.next()??, n.next()??))
        })
        .collect();
    let mut found = vec![root];
    let mut next = 0;
    while let Some(&parent) = found.get(next) {
        found.extend(all.iter().filter(|(_, p)| *p == parent).map(|(c, _)| *c));
        next += 1;
    }
    found
}

/// The program that the test below stops: it does nothing when `cargo test` runs it.
#[test]
fn a_program_that_waits_to_be_stopped() {
    let Some(folder) = std::env::var_os(FOLDER).map(PathBuf::from) else {
        return;
    };
    let watch = Watch::new();
    std::fs::create_dir(&folder).unwrap();
    watch.folder(&folder);
    // A server too, which is under no test program: only the watcher ends it.
    let socket = folder.join("t.sock");
    watch.tmux(&socket);
    let tmux = |args: &[&str]| {
        let out = Command::new("tmux")
            .arg("-S")
            .arg(&socket)
            .args(["-f", "/dev/null"])
            .args(args)
            .env_remove("TMUX")
            .output();
        out.map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
            .unwrap_or_default()
    };
    tmux(&["new-session", "-d", "sleep 600"]);
    let server = tmux(&["display", "-p", "#{pid}"]);
    assert!(
        !server.is_empty() || std::env::var_os("AGENT_FLEET_REQUIRE_TMUX").is_none(),
        "tmux is missing under AGENT_FLEET_REQUIRE_TMUX"
    );
    std::fs::write(folder.with_extension("server"), server).unwrap();
    std::fs::write(folder.join("named"), "").unwrap();
    std::thread::sleep(Duration::from_secs(120));
}

/// #2429: what stops an agent's command kills the test program and everything under it, one
/// parent after the other. The watcher is not under it, and cleans.
#[test]
fn the_watcher_outlives_a_stop_of_the_test_and_all_under_it() {
    let tmp = tempfile::tempdir().unwrap();
    let folder = tmp.path().join("watched");
    let mut test = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "a_program_that_waits_to_be_stopped"])
        .env(FOLDER, &folder)
        .stdout(std::process::Stdio::null())
        .spawn()
        .unwrap();
    wait_for("the folder was not named", || folder.join("named").exists());
    // All of them listed first: a process whose parent has ended is under nobody.
    for pid in tree(test.id()) {
        // SAFETY: the program this test started, and what it started.
        unsafe { libc::kill(pid as i32, libc::SIGKILL) };
    }
    test.wait().unwrap();
    wait_for("the watcher left the folder", || !folder.exists());
    let server = std::fs::read_to_string(folder.with_extension("server")).unwrap();
    if let Ok(server) = server.parse::<i32>() {
        // SAFETY: signal 0 only asks whether the process is there.
        wait_for("the watcher left the tmux server", || unsafe {
            libc::kill(server, 0) != 0
        });
    }
}

/// A watcher does not wait for ever for a test that does not end, or whose pipe another process
/// holds.
#[test]
fn a_watcher_cleans_after_its_time_with_the_test_still_running() {
    let tmp = tempfile::tempdir().unwrap();
    let folder = tmp.path().join("watched");
    std::fs::create_dir(&folder).unwrap();
    let watch = Watch::for_at_most(5);
    watch.folder(&folder);
    wait_for("the watcher waited past its time", || !folder.exists());
}
