//! `agent-fleet tui` with a list of hubs whose first is down (#2982), in a terminal of 80x24: only
//! the app writes to its screen, and the dead address is not asked at each refresh.

mod common;

use std::io::{Read as _, Write as _};
use std::net::{TcpListener, TcpStream};
use std::os::fd::{FromRawFd as _, OwnedFd};
use std::path::Path;
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use common::{ClosedHome as _, HubSocket, Watch};

const PATIENCE: Duration = Duration::from_secs(60);

/// Hands each request's first line to `answer`, which gives the JSON to say or, for a hub that
/// is down, nothing.
fn serve(answer: impl Fn(&str) -> Option<String> + Send + 'static) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    std::thread::spawn(move || {
        for mut c in listener.incoming().flatten() {
            let Some(line) = request(&mut c) else {
                continue;
            };
            if let Some(body) = answer(&line) {
                let _ = write!(
                    c,
                    "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\n\
                     content-length: {}\r\nconnection: close\r\n\r\n{body}",
                    body.len()
                );
            }
        }
    });
    url
}

fn request(c: &mut TcpStream) -> Option<String> {
    c.set_read_timeout(Some(Duration::from_secs(5))).ok()?;
    let mut got = Vec::new();
    let mut buf = [0; 1024];
    while !got.windows(4).any(|w| w == b"\r\n\r\n") {
        match c.read(&mut buf) {
            Ok(n @ 1..) => got.extend(&buf[..n]),
            _ => return None,
        }
    }
    Some(String::from_utf8_lossy(&got).lines().next()?.to_string())
}

/// A terminal of 80x24: this side, and the program's.
fn terminal() -> (std::fs::File, OwnedFd) {
    let (mut master, mut slave) = (-1, -1);
    let mut size = libc::winsize {
        ws_row: 24,
        ws_col: 80,
        ws_xpixel: 0,
        ws_ypixel: 0,
    };
    // SAFETY: two out-pointers, no name, the default modes, and a size that outlives the call.
    let opened = unsafe {
        libc::openpty(
            &mut master,
            &mut slave,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            // macOS wants it mutable, Linux does not.
            &raw mut size,
        )
    };
    assert_eq!(opened, 0, "{}", std::io::Error::last_os_error());
    // SAFETY: openpty just made both, and nothing else holds them.
    unsafe {
        (
            std::fs::File::from_raw_fd(master),
            OwnedFd::from_raw_fd(slave),
        )
    }
}

/// The binary with `home` as its own, and nothing of a fleet the test may run under.
fn fleet(home: &Path) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_agent-fleet"));
    for (name, _) in std::env::vars_os() {
        let ours = ["AGENT_FLEET_", "HERDR_", "TMUX"];
        if ours.iter().any(|p| name.to_string_lossy().starts_with(p)) {
            cmd.env_remove(name);
        }
    }
    cmd.closed_home(home)
        .env("AGENT_FLEET_HOME", home)
        .env("AGENT_FLEET_CONFIG_DIR", home.join("machine"));
    cmd
}

/// The state a hub of the built binary gives, so that the app can read it.
fn state_of_a_hub(home: &Path, watch: &Watch) -> String {
    std::fs::create_dir(home).unwrap();
    let socket = HubSocket::new();
    let addr = socket.addr.clone();
    let mut hub = fleet(home);
    hub.args(["hub", "--listen", &addr]);
    watch.keep(socket.spawn(&mut hub, watch));
    let hub = format!("http://{addr}");
    let got = fleet(home)
        .args(["--hub", &hub, "state", "--json"])
        .output()
        .unwrap();
    assert!(got.status.success(), "{got:?}");
    String::from_utf8(got.stdout).unwrap()
}

#[test]
fn a_dead_first_hub_leaves_the_screen_alone_and_is_asked_once() {
    let home = tempfile::tempdir().unwrap();
    let home = home.path();
    let watch = Watch::new();
    watch.folder(home);
    let state = state_of_a_hub(&home.join("hub"), &watch);
    std::fs::write(home.join("token"), "tok").unwrap();
    let (asked, reads) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)));
    let (a, r) = (asked.clone(), reads.clone());
    let down = serve(move |_| {
        a.fetch_add(1, Ordering::SeqCst);
        None
    });
    let up = serve(move |line| {
        r.fetch_add(usize::from(line.contains(" /state ")), Ordering::SeqCst);
        Some(state.clone())
    });

    let (mut master, slave) = terminal();
    let mut cmd = fleet(home);
    cmd.env("TERM", "xterm")
        .args(["--hub", &format!("{down},{up}"), "--token-file"])
        .arg(home.join("token"))
        .arg("tui")
        .stdin(slave.try_clone().unwrap())
        .stdout(slave.try_clone().unwrap())
        .stderr(slave);
    let mut tui = cmd.spawn().unwrap();
    watch.process(tui.id());
    // It holds the program's side open too: the reader below ends once all of them are closed.
    drop(cmd);

    let written = Arc::new(Mutex::new(Vec::new()));
    let (mut from, to) = (master.try_clone().unwrap(), written.clone());
    let reader = std::thread::spawn(move || {
        let mut buf = [0; 4096];
        while let Ok(n @ 1..) = from.read(&mut buf) {
            to.lock().unwrap().extend(&buf[..n]);
        }
    });
    let screen = || String::from_utf8_lossy(&written.lock().unwrap()).into_owned();
    let until = Instant::now() + PATIENCE;
    while reads.load(Ordering::SeqCst) < 4 {
        assert!(tui.try_wait().unwrap().is_none(), "ended: {}", screen());
        assert!(Instant::now() < until, "too few refreshes: {}", screen());
        std::thread::sleep(Duration::from_millis(50));
    }
    master.write_all(b"q").unwrap();
    assert!(tui.wait().unwrap().success(), "{}", screen());
    reader.join().unwrap();

    let screen = screen();
    // "No question waits for you.": it read the state. One word, since what is on the screen
    // already, a space too, is not written again.
    assert!(screen.contains("waits"), "{screen}");
    assert!(!screen.contains("cannot"), "{screen}");
    assert!(!screen.contains("now using hub"), "{screen}");
    assert_eq!(asked.load(Ordering::SeqCst), 1, "the dead address");
}
