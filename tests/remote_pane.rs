//! The pane of an agent on another machine than the hub's (#2500): a hub and two hosts of the
//! built binary, each host with its own name, data dir and tmux server; the one whose pane is read
//! reaches the hub only through a line this test slows and cuts. Skipped without tmux, unless
//! `AGENT_FLEET_REQUIRE_TMUX` is set.

mod common;

use std::io::{Read as _, Write as _};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::os::fd::{AsRawFd as _, FromRawFd as _, OwnedFd};
use std::os::unix::fs::PermissionsExt as _;
use std::os::unix::process::CommandExt as _;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use common::{HubSocket, Watch, write_script};
use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::{Error, Message};

const BIN: &str = env!("CARGO_BIN_EXE_agent-fleet");
const COORD: &str = "agent:far/s/coordinator";
/// A shell named `claude`, so the host's scan shows an agent. It writes what it reads to `$1`;
/// when `$2` appears it prints many lines.
const AGENT: &str = r#"stty raw -echo
printf 'ready-to-be-read\r\n'
(while [ ! -f "$2" ]; do sleep 0.05; done; for n in $(seq 1 3000); do printf 'line %s of a long output, long enough to fill the line it is on\r\n' $n; done; printf 'FLOOD-END\r\n') &
tee -a "$1"
"#;

/// The `tmux` in the folder `REAL`; while the file `blind` is there, the check of an open view
/// fails, by the format only it asks for. Who asked is in `asked`, by pid.
const SHIM: &str = r#"#!/bin/sh
at=${0%/shim/tmux}
case "$*" in *pane_synchronized*)
  echo $PPID >>"$at/asked"
  [ -e "$at/blind" ] && { echo 'no answer' >&2; exit 1; } ;;
esac
PATH='REAL':$PATH exec tmux "$@"
"#;

/// The folder of the machine's own `tmux`.
fn real_tmux() -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path).find(|d| d.join("tmux").is_file())
}

/// The far host's line to the hub.
struct Line {
    addr: String,
    delay_ms: Arc<AtomicU64>,
    cut: Arc<AtomicBool>,
    /// The bytes wait and arrive later, as on a line that stalls.
    held: Arc<AtomicBool>,
    open: Arc<Mutex<Vec<TcpStream>>>,
}

impl Line {
    fn to(hub: &str) -> Line {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let line = Line {
            addr: listener.local_addr().unwrap().to_string(),
            delay_ms: Arc::default(),
            cut: Arc::default(),
            held: Arc::default(),
            open: Arc::default(),
        };
        let held = line.held.clone();
        let (hub, delay, cut, open) = (
            hub.to_string(),
            line.delay_ms.clone(),
            line.cut.clone(),
            line.open.clone(),
        );
        std::thread::spawn(move || {
            for near in listener.incoming().flatten() {
                if cut.load(Ordering::SeqCst) {
                    continue;
                }
                let Ok(far) = TcpStream::connect(&hub) else {
                    continue;
                };
                for s in [&near, &far] {
                    open.lock().unwrap().push(s.try_clone().unwrap());
                }
                let back = (far.try_clone().unwrap(), near.try_clone().unwrap());
                for (mut from, mut to) in [(near, far), back] {
                    let (delay, held) = (delay.clone(), held.clone());
                    std::thread::spawn(move || {
                        let mut buf = [0; 16 * 1024];
                        while let Ok(n @ 1..) = from.read(&mut buf) {
                            std::thread::sleep(Duration::from_millis(delay.load(Ordering::SeqCst)));
                            while held.load(Ordering::SeqCst) {
                                std::thread::sleep(Duration::from_millis(50));
                            }
                            if to.write_all(&buf[..n]).is_err() {
                                break;
                            }
                        }
                        let _ = to.shutdown(Shutdown::Both);
                    });
                }
            }
        });
        line
    }

    fn cut(&self) {
        self.cut.store(true, Ordering::SeqCst);
        for s in self.open.lock().unwrap().drain(..) {
            let _ = s.shutdown(Shutdown::Both);
        }
    }

    fn mend(&self) {
        self.cut.store(false, Ordering::SeqCst);
    }
}

struct Fleet {
    watch: Watch,
    dir: tempfile::TempDir,
    addr: String,
}

impl Fleet {
    fn path(&self, at: &str) -> PathBuf {
        self.dir.path().join(at)
    }

    fn instance(&self, who: &str) -> String {
        // The host on the hub's folder is of the hub's instance, so of its tmux server.
        let who = if who == "near" { "hub" } else { who };
        let run = self.dir.path().file_name().unwrap().to_string_lossy();
        format!("{}{}", &who[..1], run.trim_start_matches(".tmp"))
    }

    fn env(&self, who: &str) -> Vec<(&'static str, String)> {
        let at = |p: &str| self.path(p).display().to_string();
        let tmux = real_tmux().map_or_else(String::new, |d| format!(":{}", d.display()));
        vec![
            (
                "PATH",
                format!("{}:/usr/local/bin:/usr/bin:/bin{tmux}", at("shim")),
            ),
            ("SHELL", "/bin/bash".into()),
            ("TERM", "xterm".into()),
            ("LANG", "C.UTF-8".into()),
            ("HOME", at(who)),
            ("AGENT_FLEET_HOME", at(&format!("{who}/data"))),
            ("AGENT_FLEET_CONFIG_DIR", at(&format!("{who}/cfg"))),
            ("TMUX_TMPDIR", at("t")),
        ]
    }

    fn command(&self, who: &str) -> Command {
        let mut cmd = Command::new(BIN);
        cmd.env_clear()
            .envs(self.env(who))
            .current_dir(self.dir.path())
            .args(["--instance", &self.instance(who)]);
        cmd
    }

    fn run(&self, who: &str, args: &[&str]) -> String {
        let out = self.command(who).args(args).output().unwrap();
        let said = format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(out.status.success(), "{args:?}: {said}\n{}", self.logs());
        said
    }

    /// `agent-fleet <args>` as a person runs it: on a terminal, and under no agent, also where
    /// an agent runs the test. The shell ends at once, so the command leaves this process tree.
    /// `yes` is typed when it asks. The command's words and its `exit=N`.
    fn as_person(&self, who: &str, args: &[&str], answer: &str) -> String {
        let (mut master, slave) = terminal();
        let script = r#"exec 3<&0; (sleep 0.5; "$0" "$@" <&3; echo "exit=$?") &"#;
        let mut cmd = Command::new("/bin/sh");
        cmd.env_clear()
            .envs(self.env(who))
            .current_dir(self.dir.path())
            .args(["-c", script, BIN, "--instance", &self.instance(who)])
            .args(args)
            .stdin(slave.try_clone().unwrap())
            .stdout(slave.try_clone().unwrap())
            .stderr(slave);
        assert!(cmd.status().unwrap().success());
        drop(cmd);
        let (mut said, mut buf, mut answered) = (String::new(), [0; 4096], false);
        // Its last line ends the read: the other end may be held on by what another test
        // spawned meanwhile.
        let done =
            |said: &str| (said.split_once("exit=")).is_some_and(|(_, after)| after.contains('\n'));
        while !done(&said) {
            let mut ready = libc::pollfd {
                fd: master.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            };
            // SAFETY: one descriptor, ours, and a bounded wait.
            let polled = unsafe { libc::poll(&mut ready, 1, 60_000) };
            assert!(polled > 0, "{args:?} never ended: {said}");
            let Ok(n @ 1..) = master.read(&mut buf) else {
                break;
            };
            said.push_str(&String::from_utf8_lossy(&buf[..n]));
            if !answered && said.contains("Type yes to turn it on:") {
                answered = true;
                master.write_all(format!("{answer}\n").as_bytes()).unwrap();
            }
        }
        said.replace("\r\n", "\n")
    }

    /// What an agent's run of `agent-fleet <args>` says, and whether it passed.
    fn as_agent(&self, who: &str, args: &[&str]) -> (bool, String) {
        let mut cmd = self.command(who);
        let out = cmd.env("CLAUDECODE", "1").args(args).output().unwrap();
        let said = String::from_utf8_lossy(&out.stderr).into_owned();
        (out.status.success(), said)
    }

    fn log(&self, name: &str) -> std::fs::File {
        std::fs::File::create(self.path(&format!("{name}.log"))).unwrap()
    }

    fn logs(&self) -> String {
        (["hub", "far", "other", "near"].iter())
            .map(|n| {
                let log = std::fs::read_to_string(self.path(&format!("{n}.log")));
                format!("\n--- {n}\n{}", log.unwrap_or_default())
            })
            .collect()
    }

    fn tmux(&self, who: &str, args: &[&str]) -> String {
        let out = Command::new("tmux")
            .env_clear()
            .envs(self.env(who))
            .current_dir(self.dir.path())
            .args(["-L", &format!("agent-fleet-{}", self.instance(who))])
            .args(["-f", "/dev/null"])
            .args(args)
            .output()
            .unwrap();
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    }

    /// A marked window of `who`'s tmux server with an agent `name` in it.
    fn agent(&self, who: &str, name: &str) -> String {
        let dir = self.dir.path().display();
        let command = format!("{dir}/claude {dir}/agent.sh {dir}/got-{name} {dir}/flood-{name}");
        let pane = self.tmux(
            who,
            &[
                "new-window",
                "-d",
                "-P",
                "-F",
                "#{pane_id}",
                "-t",
                "=s:",
                &command,
            ],
        );
        self.tmux(who, &["set-option", "-w", "-t", &pane, "@fleet", "1"]);
        self.tmux(who, &["set-option", "-p", "-t", &pane, "@fleet_name", name]);
        pane
    }

    /// The status and body of one request to the hub.
    fn http(&self, method: &str, path: &str, token: &str, body: &str) -> (u16, String) {
        let mut c = TcpStream::connect(&self.addr).unwrap();
        write!(
            c,
            "{method} {path} HTTP/1.1\r\nHost: {}\r\nAuthorization: Bearer {token}\r\n\
             Content-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            self.addr,
            body.len()
        )
        .unwrap();
        let mut said = String::new();
        c.read_to_string(&mut said).unwrap();
        let status = said.split(' ').nth(1).unwrap().parse().unwrap();
        let body = said.split_once("\r\n\r\n").map_or("", |(_, b)| b);
        (status, body.to_string())
    }

    fn token(&self) -> String {
        let file = self.path("hub/data/token");
        std::fs::read_to_string(file).unwrap().trim().to_string()
    }

    fn until<T>(&self, what: &str, mut look: impl FnMut() -> Option<T>) -> T {
        let until = Instant::now() + Duration::from_secs(60);
        loop {
            if let Some(found) = look() {
                return found;
            }
            assert!(Instant::now() < until, "never: {what}{}", self.logs());
            std::thread::sleep(Duration::from_millis(100));
        }
    }

    /// The seat of `agent` as `/board/panes` says it.
    fn seat(&self, agent: &str) -> Option<Value> {
        let (_, body) = self.http("GET", "/board/panes", &self.token(), "");
        let v: Value = serde_json::from_str(&body).ok()?;
        v["panes"]
            .as_array()?
            .iter()
            .find(|p| p["agent"] == agent)
            .cloned()
    }

    /// How often the hub has said that host `far` offers its panes.
    fn offers(&self) -> usize {
        let logs = self.logs();
        let offers = "hub: host far offers its panes";
        logs.matches(offers).count() - logs.matches(&format!("{offers} no more")).count()
    }

    /// An offer beyond the `before` there were, and it stands. Count them before what ends one:
    /// the hub can take a moment to see it end, and the old offer reads as standing (#2536).
    fn offered(&self, what: &str, before: usize) {
        // The list alone does not say it: it waits a while for a host that left.
        let offers = "hub: host far offers its panes";
        self.until(what, || {
            let logs = self.logs();
            let last = &logs[logs.rfind(offers)?..];
            let gone = last[offers.len()..].starts_with(" no more");
            let seat = self.seat(COORD)?;
            (self.offers() > before && !gone && seat["reason"].is_null()).then_some(())
        });
    }

    fn start() -> (Fleet, Line) {
        let dir = tempfile::tempdir().unwrap();
        for sub in ["t", "hub/data", "far/cfg", "other/cfg"] {
            std::fs::create_dir_all(dir.path().join(sub)).unwrap();
        }
        let shell = dir.path().join("claude");
        std::os::unix::fs::symlink("/bin/bash", &shell).unwrap();
        write_script(&dir.path().join("agent.sh"), AGENT);
        std::fs::create_dir(dir.path().join("shim")).unwrap();
        let real = real_tmux().unwrap().display().to_string();
        write_script(&dir.path().join("shim/tmux"), &SHIM.replace("REAL", &real));
        // A host puts its login shell's path first, and a Mac's has the real tmux before the shim.
        // This file is read after the system's own.
        let first = format!("PATH='{}':$PATH\n", dir.path().join("shim").display());
        for who in ["hub", "far", "other"] {
            std::fs::write(dir.path().join(who).join(".bash_profile"), &first).unwrap();
        }
        let socket = HubSocket::new();
        let watch = Watch::new();
        watch.folder(dir.path());
        let fleet = Fleet {
            watch,
            addr: socket.addr.clone(),
            dir,
        };
        let mut hub = fleet.command("hub");
        hub.args(["hub", "--listen", &socket.addr]);
        hub.stdout(Stdio::null()).stderr(fleet.log("hub"));
        // As one started with `&` from a script: it ignores Ctrl+C.
        // SAFETY: `signal` is async-signal-safe, and it runs in the child alone.
        unsafe {
            hub.pre_exec(|| {
                libc::signal(libc::SIGINT, libc::SIG_IGN);
                Ok(())
            });
        }
        let hub = socket.spawn(&mut hub, &fleet.watch);
        std::fs::write(fleet.path("hub.pid"), hub.id().to_string()).unwrap();
        fleet.watch.keep(hub);
        let line = Line::to(&fleet.addr);
        // SAFETY: getuid only reads.
        let uid = unsafe { libc::getuid() };
        for (who, hub) in [("far", &line.addr), ("other", &fleet.addr)] {
            let server = format!("t/tmux-{uid}/agent-fleet-{}", fleet.instance(who));
            fleet.watch.tmux(&fleet.path(&server));
            std::fs::write(
                fleet.path(&format!("{who}/cfg/fleet.toml")),
                "mux = \"tmux\"\nsession = \"s\"\n",
            )
            .unwrap();
            fleet.tmux(
                who,
                &[
                    "new-session",
                    "-d",
                    "-s",
                    "s",
                    "-x",
                    "100",
                    "-y",
                    "30",
                    "sleep 900",
                ],
            );
            fleet.host(who, hub);
        }
        (fleet, line)
    }

    /// Starts the host `who`, which dials `hub`. Its pid.
    fn host(&self, who: &str, hub: &str) -> u32 {
        let log = std::fs::File::options()
            .create(true)
            .append(true)
            .open(self.path(&format!("{who}.log")))
            .unwrap();
        let mut host = self.command(who);
        host.args(["host", "--session", "s", "--host-name", who])
            .args(["--hub", &format!("http://{hub}"), "--token-file"])
            .arg(self.path("hub/data/token"))
            .stdout(Stdio::null())
            .stderr(log);
        let child = host.spawn().unwrap();
        let pid = child.id();
        std::fs::write(self.path(&format!("{who}.pid")), pid.to_string()).unwrap();
        self.watch.keep(child);
        pid
    }
}

/// Replaces `file` in one step, as the program writes it: a host that reads it half written takes
/// its panes as turned off and hangs up.
fn rewrite(file: &std::path::Path, text: &str) {
    let new = file.with_extension("new");
    std::fs::write(&new, text).unwrap();
    std::fs::rename(&new, file).unwrap();
}

/// A terminal: the master's end, and the one a program is given.
fn terminal() -> (std::fs::File, OwnedFd) {
    let (mut master, mut slave) = (-1, -1);
    // SAFETY: two out-pointers, and no name, modes or size.
    let opened = unsafe {
        libc::openpty(
            &mut master,
            &mut slave,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        )
    };
    assert_eq!(opened, 0, "{}", std::io::Error::last_os_error());
    for fd in [master, slave] {
        // SAFETY: a flag on a descriptor just made.
        unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) };
    }
    // SAFETY: openpty just made both, and nothing else holds them.
    unsafe {
        (
            std::fs::File::from_raw_fd(master),
            OwnedFd::from_raw_fd(slave),
        )
    }
}

type Socket =
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

async fn view(fleet: &Fleet) -> Socket {
    view_of(fleet, COORD).await
}

async fn view_of(fleet: &Fleet, agent: &str) -> Socket {
    let url = format!("ws://{}/board/pane?agent={agent}", fleet.addr);
    let mut request = url.into_client_request().unwrap();
    let hex: String = fleet.token().bytes().map(|b| format!("{b:02x}")).collect();
    let headers = request.headers_mut();
    headers.insert("origin", format!("http://{}", fleet.addr).parse().unwrap());
    let offered = format!("agent-fleet.pane, token.{hex}");
    headers.insert("sec-websocket-protocol", offered.parse().unwrap());
    tokio_tungstenite::connect_async(request).await.unwrap().0
}

/// A view of the far pane up to the first message `wanted`, and what came until then. Opened
/// again as the page does while the far host dials in again (#2688): `gone` without `final`.
async fn view_until(fleet: &Fleet, wanted: impl Fn(&Value) -> bool) -> (Socket, Vec<Value>) {
    const TRIES: u32 = 120;
    let mut last = Value::Null;
    for _ in 0..TRIES {
        let mut v = view(fleet).await;
        let mut said = Vec::new();
        while let Some(message) = next(&mut v).await {
            if message["type"] == "gone" {
                assert!(message["final"].is_null(), "{message}");
                last = message;
                break;
            }
            let is = wanted(&message);
            said.push(message);
            if is {
                return (v, said);
            }
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    panic!(
        "no view in {TRIES} tries, the last end: {last}{}",
        fleet.logs()
    );
}

/// The next message of the hub's; `None` once it closed.
async fn next(socket: &mut Socket) -> Option<Value> {
    loop {
        let got = tokio::time::timeout(Duration::from_secs(30), socket.next());
        match got.await.expect("the hub said nothing for 30 s")? {
            Ok(Message::Text(text)) => return Some(serde_json::from_str(&text).unwrap()),
            Ok(Message::Close(_)) | Err(_) => return None,
            Ok(_) => {}
        }
    }
}

async fn message(socket: &mut Socket, kind: &str) -> Value {
    loop {
        let said = next(socket)
            .await
            .unwrap_or_else(|| panic!("closed before {kind}"));
        if said["type"] == kind {
            return said;
        }
        assert_ne!(said["type"], "gone", "before {kind}: {said}");
    }
}

fn base64(text: &str) -> Vec<u8> {
    let six = |c: u8| match c {
        b'A'..=b'Z' => Some(c - b'A'),
        b'a'..=b'z' => Some(c - b'a' + 26),
        b'0'..=b'9' => Some(c - b'0' + 52),
        b'+' => Some(62),
        b'/' => Some(63),
        _ => None,
    };
    let (mut out, mut held, mut bits) = (Vec::new(), 0u32, 0);
    for v in text.bytes().filter_map(six) {
        held = (held << 6) | u32::from(v);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((held >> bits) as u8);
        }
    }
    out
}

/// The frames until the screen showed `want`.
async fn screen(socket: &mut Socket, want: &str) {
    let mut seen = String::new();
    while !seen.contains(want) {
        let frame = message(socket, "terminal.frame").await;
        let bytes = base64(frame["bytes"].as_str().unwrap());
        seen.push_str(&String::from_utf8_lossy(&bytes));
        let mut from = seen.len().saturating_sub(4096);
        while !seen.is_char_boundary(from) {
            from += 1;
        }
        seen.drain(..from);
    }
}

/// How a `/host/…` address or a hub route answers this token.
async fn dial(fleet: &Fleet, path: &str, token: &str) -> u16 {
    let mut request = format!("ws://{}{path}", fleet.addr)
        .into_client_request()
        .unwrap();
    let bearer = format!("Bearer {token}").parse().unwrap();
    request.headers_mut().insert("authorization", bearer);
    match tokio_tungstenite::connect_async(request).await {
        Ok(_) => 101,
        Err(Error::Http(r)) => r.status().as_u16(),
        Err(e) => panic!("{path}: {e}"),
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_pane_on_another_machine_is_read_and_never_typed_into() {
    if Command::new("tmux").arg("-V").output().is_err() {
        assert!(
            std::env::var_os("AGENT_FLEET_REQUIRE_TMUX").is_none(),
            "no tmux"
        );
        eprintln!("skipped: no tmux");
        return;
    }
    let (fleet, line) = Fleet::start();
    let coordinator = fleet.agent("far", "coordinator");
    let role = json!({
        "id": "01ARZ3NDEKTSV4RRFFQ69G5FA1", "v": 1, "ts": "2030-01-01T00:00:00Z",
        "actor": {"kind": "agent", "id": COORD}, "project": "p", "type": "agent.role",
        "data": {"agent": COORD, "level": "root-coordinator"},
    });
    fleet.until("the far host reports its agent", || {
        let (status, _) = fleet.http("POST", "/events", &fleet.token(), &role.to_string());
        (status == 200 && fleet.seat(COORD).is_some()).then_some(())
    });

    // Off: the board says why, and both commands that turn it on.
    let seat = fleet.seat(COORD).unwrap();
    assert_eq!(seat["remote"], true, "{seat}");
    assert!(seat["reason"].as_str().unwrap().contains("far"), "{seat}");
    assert_eq!(seat["commands"].as_array().unwrap().len(), 3, "{seat}");
    let mut off = view(&fleet).await;
    assert_eq!(message(&mut off, "machine").await["typing"], false);
    let end = message(&mut off, "answers").await;
    assert_eq!(end["type"], "answers");
    let end = next(&mut off).await.unwrap();
    assert_eq!(
        (&end["type"], &end["final"]),
        (&json!("gone"), &json!(true)),
        "{end}"
    );

    // Its own token: in a file of its own, which opens the two sockets and nothing else.
    let token_file = fleet.path("panes.token");
    fleet.run(
        "hub",
        &[
            "mint-token",
            "panes:far",
            "--out",
            token_file.to_str().unwrap(),
        ],
    );
    let table = fleet.path("hub/data/pane-tokens");
    let mode = |p: &PathBuf| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode(&table), 0o600);
    assert_eq!(mode(&token_file), 0o600);
    let scoped = std::fs::read_to_string(fleet.path("hub/data/hub-tokens")).unwrap_or_default();
    assert!(!scoped.contains("panes:"), "{scoped}");
    let token = std::fs::read_to_string(&token_file).unwrap();
    for path in ["/events", "/state", "/board", "/board/panes"] {
        assert_eq!(fleet.http("GET", path, &token, "").0, 401, "{path}");
    }
    assert_eq!(
        fleet.http("POST", "/events", &token, &role.to_string()).0,
        401
    );
    let host_token = fleet.path("host.token");
    fleet.run(
        "hub",
        &[
            "mint-token",
            "host:spare",
            "--out",
            host_token.to_str().unwrap(),
        ],
    );
    let host_token = std::fs::read_to_string(host_token).unwrap();
    for refused in [fleet.token(), host_token] {
        assert_eq!(dial(&fleet, "/host/panes", &refused).await, 401);
        assert_eq!(dial(&fleet, "/host/pane?view=1", &refused).await, 401);
    }

    let on = ["panes", "on", token_file.to_str().unwrap()];
    let (done, said) = fleet.as_agent("far", &on);
    assert!(!done && said.contains("the person's"), "{said}");
    assert!(!fleet.path("far/cfg/panes.toml").exists());
    let said = fleet.as_person("far", &on, "");
    assert!(said.contains("exit=0"), "{said}");
    assert!(
        said.contains("Every agent on the hub's machine could too."),
        "{said}"
    );
    assert_eq!(mode(&fleet.path("far/cfg/pane-token")), 0o600);
    fleet.offered("the far host connects", 0);
    // Minting cut nothing off: what the far host sees still arrives.
    let lead = fleet.agent("far", "lead");
    fleet.until("the far host still reports", || {
        let (_, state) = fleet.http("GET", "/state", &fleet.token(), "");
        state.contains("agent:far/s/lead").then_some(())
    });

    let mut seen = view(&fleet).await;
    let machine = message(&mut seen, "machine").await;
    assert_eq!(
        (&machine["host"], &machine["typing"]),
        (&json!("far"), &json!(false))
    );
    screen(&mut seen, "ready-to-be-read").await;
    let say = async |socket: &mut Socket, said: Value| {
        socket
            .send(Message::Text(said.to_string().into()))
            .await
            .unwrap();
    };
    say(&mut seen, json!({"type": "probe", "n": 7})).await;
    assert_eq!(message(&mut seen, "probed").await["n"], 7);
    for input in [
        json!({"type": "text", "text": "typed-from-the-board\r", "n": 8}),
        json!({"type": "paste", "text": "pasted", "n": 9}),
        json!({"type": "send", "text": "sent", "n": 10}),
    ] {
        say(&mut seen, input.clone()).await;
        assert_eq!(message(&mut seen, "refused").await["n"], input["n"]);
    }
    let got = std::fs::read_to_string(fleet.path("got-coordinator")).unwrap_or_default();
    assert_eq!(got, "", "something reached the pane");

    // A slow line: the whole long output still arrives, in order, to its end.
    line.delay_ms.store(20, Ordering::SeqCst);
    std::fs::write(fleet.path("flood-coordinator"), "").unwrap();
    screen(&mut seen, "FLOOD-END").await;
    line.delay_ms.store(0, Ordering::SeqCst);

    // What stands in the pane while its host cannot prove whose it is stays there (#2879).
    let tty = fleet.tmux(
        "far",
        &["display-message", "-p", "-t", &coordinator, "#{pane_tty}"],
    );
    let print = |text: &str| std::fs::write(&tty, format!("\x1b[2J\x1b[H{text}\r\n")).unwrap();
    // Else `blind` blinds nobody, and the view is waited for in vain.
    let far = std::fs::read_to_string(fleet.path("far.pid")).unwrap();
    fleet.until("the far host checks its pane through the shim", || {
        let asked = std::fs::read_to_string(fleet.path("asked")).ok()?;
        asked.lines().any(|pid| pid == far).then_some(())
    });
    std::fs::write(fleet.path("blind"), "").unwrap();
    assert_eq!(message(&mut seen, "stale").await["on"], true);
    print("nobodys-business");
    let quiet = tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            let said = next(&mut seen).await.expect("the view goes on");
            assert_ne!(said["type"], "terminal.frame", "an unproved screen left");
        }
    });
    assert!(quiet.await.is_err());
    print("proved-again");
    std::fs::remove_file(fleet.path("blind")).unwrap();
    assert_eq!(message(&mut seen, "stale").await["on"], false);
    let mut shown = String::new();
    while !shown.contains("proved-again") {
        let frame = message(&mut seen, "terminal.frame").await;
        let bytes = base64(frame["bytes"].as_str().unwrap());
        shown.push_str(&String::from_utf8_lossy(&bytes));
        assert!(!shown.contains("nobodys-business"), "{shown}");
    }

    // Four at once, and the fifth is told.
    let mut more = Vec::new();
    for _ in 0..3 {
        let mut v = view(&fleet).await;
        message(&mut v, "terminal.frame").await;
        more.push(v);
    }
    let mut fifth = view(&fleet).await;
    message(&mut fifth, "answers").await;
    let end = next(&mut fifth).await.unwrap();
    assert!(end["reason"].as_str().unwrap().contains("4 views"), "{end}");
    assert!(end["final"].is_null(), "{end}");
    drop(more);

    // The line is cut: not final, and the same view opens again once it is back.
    line.cut();
    let end = loop {
        let said = next(&mut seen).await.expect("closed with no word");
        if said["type"] == "gone" {
            break said;
        }
    };
    assert!(end["final"].is_null(), "{end}");
    // Opened at once, before the host is back: tried again, not given up.
    let mut early = view(&fleet).await;
    message(&mut early, "answers").await;
    let end = next(&mut early).await.unwrap();
    assert_eq!(
        (&end["type"], &end["final"]),
        (&json!("gone"), &Value::Null),
        "{end}"
    );
    line.mend();
    // As the page does: it opens again, without waiting for the list.
    let started = Instant::now();
    let mut again = loop {
        let mut v = view(&fleet).await;
        message(&mut v, "answers").await;
        let said = next(&mut v).await.unwrap();
        if said["type"] == "terminal.frame" {
            break v;
        }
        assert!(said["final"].is_null(), "{said}");
        assert!(
            started.elapsed() < Duration::from_secs(60),
            "{}",
            fleet.logs()
        );
        tokio::time::sleep(Duration::from_millis(500)).await;
    };

    // The token is taken away: the open view ends and the host is refused.
    let lines = std::fs::read_to_string(&table).unwrap();
    let before = fleet.offers();
    std::fs::write(&table, "").unwrap();
    let end = loop {
        let said = next(&mut again).await.expect("closed with no word");
        if said["type"] == "gone" {
            break said;
        }
    };
    assert!(end["reason"].is_string(), "{end}");
    fleet.until("the host is offered no more", || {
        fleet
            .seat(COORD)
            .filter(|s| s["reason"].is_string())
            .map(|_| ())
    });
    std::fs::write(&table, lines).unwrap();
    fleet.offered("the token is back", before);

    // Its owner turns it off: the open view ends for good, at once.
    let mut last = view(&fleet).await;
    message(&mut last, "terminal.frame").await;
    let before = fleet.offers();
    let asked = Instant::now();
    fleet.run("far", &["panes", "off"]);
    let end = loop {
        let said = next(&mut last).await.expect("closed with no word");
        if said["type"] == "gone" {
            break said;
        }
    };
    assert_eq!(end["final"], true, "{end}");
    assert!(
        asked.elapsed() < Duration::from_secs(5),
        "{:?}",
        asked.elapsed()
    );

    // On again: the link is written again, so `doctor` does not say what was.
    fleet.as_person("far", &["panes", "on", token_file.to_str().unwrap()], "");
    fleet.offered("turned on again", before);
    let link = fleet.path("far/data/panes-link");
    fleet.until("the link is noted", || {
        std::fs::read_to_string(&link)
            .ok()
            .filter(|l| l == "connected")
    });

    // A second host of this machine: one of the two offers, and neither pushes the other off.
    let offers = || {
        fleet
            .logs()
            .matches("hub: host far offers its panes")
            .count()
    };
    let before = offers();
    let mut second = fleet.command("far");
    second
        .args(["host", "--session", "t", "--host-name", "far"])
        .args(["--hub", &format!("http://{}", line.addr), "--token-file"])
        .arg(fleet.path("hub/data/token"))
        .stdout(Stdio::null())
        .stderr(fleet.log("second"));
    fleet.watch.keep(second.spawn().unwrap());
    tokio::time::sleep(Duration::from_secs(8)).await;
    assert_eq!(offers(), before, "{}", fleet.logs());

    // Nothing typed is anywhere on either side.
    for dir in ["hub/data", "far/data"] {
        let found = Command::new("grep")
            .args(["-rl", "typed-from-the-board"])
            .arg(fleet.path(dir))
            .output()
            .unwrap();
        assert_eq!(String::from_utf8_lossy(&found.stdout), "", "{dir}");
    }
    let logs = fleet.logs();
    assert!(!logs.contains("typed-from-the-board"));
    // Both sides say who is watched, and neither what is on the screen.
    assert!(
        logs.contains("hub: the board opened a view of agent:far/s/coordinator"),
        "{logs}"
    );
    assert!(
        logs.contains("host: a view of agent:far/s/coordinator opened"),
        "{logs}"
    );
    assert!(!logs.contains("ready-to-be-read"), "{logs}");
    fleet.tmux("far", &["kill-pane", "-t", &lead]);
    let _ = &fleet.watch;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_pane_on_another_machine_is_typed_into_only_where_its_owner_says_so() {
    if Command::new("tmux").arg("-V").output().is_err() {
        assert!(
            std::env::var_os("AGENT_FLEET_REQUIRE_TMUX").is_none(),
            "no tmux"
        );
        eprintln!("skipped: no tmux");
        return;
    }
    let (fleet, line) = Fleet::start();
    let pane = fleet.agent("far", "coordinator");
    let role = json!({
        "id": "01ARZ3NDEKTSV4RRFFQ69G5FA1", "v": 1, "ts": "2030-01-01T00:00:00Z",
        "actor": {"kind": "agent", "id": COORD}, "project": "p", "type": "agent.role",
        "data": {"agent": COORD, "level": "root-coordinator"},
    });
    fleet.until("the far host reports its agent", || {
        let (status, _) = fleet.http("POST", "/events", &fleet.token(), &role.to_string());
        (status == 200 && fleet.seat(COORD).is_some()).then_some(())
    });
    let token_file = fleet.path("panes.token");
    let out = token_file.to_str().unwrap();
    fleet.run("hub", &["mint-token", "panes:far", "--out", out]);
    let said = fleet.as_person("far", &["panes", "on", out], "");
    assert!(said.contains("exit=0"), "{said}");
    fleet.offered("the far host connects", 0);

    // Typing is a person's to turn on: not an agent's, not a script's, and not without `yes`.
    let setting = fleet.path("far/cfg/panes.toml");
    let reads = std::fs::read_to_string(&setting).unwrap();
    let on = ["panes", "typing", "on"];
    let (done, said) = fleet.as_agent("far", &on);
    assert!(!done && said.contains("the person's"), "{said}");
    let no_terminal = fleet.command("far").args(on).output().unwrap();
    assert!(!no_terminal.status.success());
    let said = fleet.as_person("far", &on, "no");
    assert!(said.contains("exit=1"), "{said}");
    assert_eq!(std::fs::read_to_string(&setting).unwrap(), reads);
    let said = fleet.as_person("far", &on, "yes");
    assert!(said.contains("exit=0"), "{said}");
    assert!(said.contains("Who can type then:"), "{said}");
    let typing = std::fs::read_to_string(&setting).unwrap();

    // As the page does: with the newest beat it has had.
    let at = AtomicU64::new(0);
    let say = async |socket: &mut Socket, mut said: Value| {
        said["beat"] = at.load(Ordering::SeqCst).into();
        let said = Message::Text(said.to_string().into());
        socket.send(said).await.unwrap();
    };
    let beaten = async |socket: &mut Socket| {
        let beat = message(socket, "beat").await;
        at.store(beat["at"].as_u64().unwrap(), Ordering::SeqCst);
    };
    // A view that types: the second `machine`, before the first frame.
    let typed_view = async || {
        let types = |m: &Value| m["type"] == "machine" && m["typing"] == true;
        let (mut v, said) = view_until(&fleet, types).await;
        let first = said.iter().find(|m| m["type"] == "machine").unwrap();
        assert_eq!(first["typing"], false);
        // Any frame: what was typed has written over the pane's first words.
        beaten(&mut v).await;
        v
    };
    let got = || std::fs::read_to_string(fleet.path("got-coordinator")).unwrap_or_default();
    let ended = async |socket: &mut Socket| loop {
        let said = next(socket).await.expect("closed with no word");
        if said["type"] == "gone" {
            break said;
        }
    };

    let mut page = typed_view().await;
    for (input, lands) in [
        (
            json!({"type": "text", "text": "words-typed\r", "n": 1}),
            "words-typed",
        ),
        (
            json!({"type": "paste", "text": "words-pasted", "n": 2}),
            "words-pasted",
        ),
        (json!({"type": "key", "key": "up", "n": 3}), "[A"),
        (
            json!({"type": "send", "text": "words-sent", "files": [], "n": 4}),
            "words-sent\r",
        ),
    ] {
        beaten(&mut page).await;
        say(&mut page, input.clone()).await;
        assert_eq!(message(&mut page, "typed").await["n"], input["n"]);
        fleet.until(lands, || got().contains(lands).then_some(()));
    }
    say(&mut page, json!({"type": "history"})).await;
    assert!(message(&mut page, "refused").await["n"].is_null());

    // A line that stalls hands over later what was typed into it: too late by then, and the
    // host says so of each. Meanwhile the hub says so itself.
    beaten(&mut page).await;
    line.held.store(true, Ordering::SeqCst);
    say(
        &mut page,
        json!({"type": "text", "text": "held-key\r", "n": 20}),
    )
    .await;
    let send = json!({"type": "send", "text": "held-message", "files": [], "n": 21});
    say(&mut page, send).await;
    tokio::time::sleep(Duration::from_secs(7)).await;
    say(
        &mut page,
        json!({"type": "text", "text": "stalled-key\r", "n": 22}),
    )
    .await;
    let no = message(&mut page, "refused").await;
    assert_eq!(no["n"], 22, "{no}");
    assert!(no["reason"].as_str().unwrap().contains("stalled"), "{no}");
    line.held.store(false, Ordering::SeqCst);
    for n in [20, 21] {
        let no = message(&mut page, "refused").await;
        assert_eq!(no["n"], n, "{no}");
        assert!(no["reason"].as_str().unwrap().contains("too late"), "{no}");
    }

    // A cut line: what was typed into it is never typed afterwards.
    let before = fleet.offers();
    line.cut();
    say(
        &mut page,
        json!({"type": "text", "text": "into-the-cut\r", "n": 5}),
    )
    .await;
    assert!(ended(&mut page).await["final"].is_null());
    line.mend();
    fleet.offered("the far host is back", before);

    // A page that gave its name: the line goes with its answer on the way, and what it sends
    // again on the next one is typed once, in order.
    let named = async |page: &mut Socket, sent: u64, ended: u64| {
        let name = json!({"type": "name", "name": "tab", "sent": sent, "ended": ended, "after": 0});
        say(page, name).await;
        let said = message(page, "named").await;
        assert_eq!(said["on"], true);
        said["known"] == true
    };
    let mut page = typed_view().await;
    assert!(!named(&mut page, 0, 0).await);
    let first = json!({"type": "text", "text": "named-one\r", "n": 1, "after": 0});
    say(&mut page, first.clone()).await;
    fleet.until("typed", || got().contains("named-one").then_some(()));
    let before = fleet.offers();
    line.cut();
    ended(&mut page).await;
    line.mend();
    fleet.offered("the far host is back again", before);
    let mut page = typed_view().await;
    assert!(named(&mut page, 1, 0).await, "the host still knows it");
    let second = json!({"type": "text", "text": "named-two\r", "n": 2, "after": 0});
    for mut input in [first, second] {
        input["kept"] = true.into();
        say(&mut page, input).await;
    }
    while message(&mut page, "typed").await["n"] != 2 {}
    // `typed` says tmux took the keys; the program writes its file a moment later.
    fleet.until("named-two in the file", || {
        got().contains("named-two").then_some(())
    });
    let typed = got();
    assert_eq!(typed.matches("named-one").count(), 1, "{typed}");
    assert!(typed.find("named-one") < typed.find("named-two"), "{typed}");

    // The host's service is stopped: its last word reaches the page through the hub, and the
    // page goes on with the next host.
    let before = fleet.offers();
    let pid = std::fs::read_to_string(fleet.path("far.pid")).unwrap();
    // SAFETY: a signal to the host this test started and still holds as its child.
    assert_eq!(
        unsafe { libc::kill(pid.parse().unwrap(), libc::SIGTERM) },
        0
    );
    let stopped = Instant::now();
    assert_eq!(message(&mut page, "last").await["n"], 2);
    ended(&mut page).await;
    eprintln!("the view ended {:?} after the stop", stopped.elapsed());
    fleet.host("far", &line.addr);
    fleet.offered("the next far host connects", before);
    let mut page = typed_view().await;
    assert!(!named(&mut page, 2, 2).await, "it begins with no names");
    let third = json!({"type": "text", "text": "named-three\r", "n": 3, "after": 0});
    say(&mut page, third).await;
    assert_eq!(message(&mut page, "typed").await["n"], 3);
    // Counted once the third line is in the file, so that the count is final.
    fleet.until("named-three in the file", || {
        got().contains("named-three").then_some(())
    });
    assert_eq!(got().matches("named-").count(), 3);

    let mut page = typed_view().await;

    // The word goes while the view is open: nothing more is written, and the view ends for the
    // page to come back to, reading.
    rewrite(&setting, &reads);
    let asked = Instant::now();
    say(
        &mut page,
        json!({"type": "text", "text": "after-off\r", "n": 6}),
    )
    .await;
    let end = ended(&mut page).await;
    assert!(end["final"].is_null(), "{end}");
    // The host looks each second; a loaded machine takes its time over the rest.
    eprintln!("the view ended {:?} after the word went", asked.elapsed());
    assert!(asked.elapsed() < Duration::from_secs(20), "{end}");
    let framed = |m: &Value| m["type"] == "terminal.frame";
    let (mut read, said) = view_until(&fleet, framed).await;
    let kinds: Vec<_> = said.iter().map(|m| m["type"].clone()).collect();
    assert_eq!(
        kinds[kinds.len() - 2..],
        ["answers", "terminal.frame"],
        "{kinds:?}"
    );
    say(
        &mut read,
        json!({"type": "text", "text": "while-reading\r", "n": 7}),
    )
    .await;
    assert_eq!(message(&mut read, "refused").await["n"], 7);

    // Off is anybody's, an agent's too.
    rewrite(&setting, &typing);
    let (done, said) = fleet.as_agent("far", &["panes", "typing", "off"]);
    assert!(done, "{said}");
    assert_eq!(std::fs::read_to_string(&setting).unwrap(), reads);

    // A shell in the agent's pane gets nothing.
    rewrite(&setting, &typing);
    let mut page = typed_view().await;
    let shell = format!("cat >> {}", fleet.path("got-shell").display());
    fleet.tmux("far", &["respawn-pane", "-k", "-t", &pane, &shell]);
    fleet.until("the shell is there", || {
        fleet.path("got-shell").exists().then_some(())
    });
    say(
        &mut page,
        json!({"type": "text", "text": "to-a-shell\r", "n": 8}),
    )
    .await;
    ended(&mut page).await;
    let shell = std::fs::read_to_string(fleet.path("got-shell")).unwrap();
    assert_eq!(shell, "");

    for never in [
        "held-key",
        "held-message",
        "stalled-key",
        "into-the-cut",
        "after-off",
        "while-reading",
        "to-a-shell",
    ] {
        assert!(!got().contains(never), "{never}");
    }
    let logs = fleet.logs();
    for words in ["words-typed", "words-pasted", "words-sent", "into-the-cut"] {
        assert!(!logs.contains(words), "{words} is in a log");
        for dir in ["hub/data", "far/data"] {
            let found = Command::new("grep")
                .args(["-rl", words])
                .arg(fleet.path(dir))
                .output()
                .unwrap();
            assert_eq!(String::from_utf8_lossy(&found.stdout), "", "{dir}");
        }
    }
    assert!(
        logs.contains("hub: the board typed into agent:far/s/coordinator"),
        "{logs}"
    );
    assert!(
        logs.contains("host: agent:far/s/coordinator is typed into"),
        "{logs}"
    );
}

/// #2500: a host on the hub's own data folder under a name that is not the machine's. Its pane
/// is this machine's while it runs, and another computer's while it does not.
#[tokio::test(flavor = "multi_thread")]
async fn a_host_of_the_hubs_folder_under_another_name_opens_here() {
    if Command::new("tmux").arg("-V").output().is_err() {
        assert!(
            std::env::var_os("AGENT_FLEET_REQUIRE_TMUX").is_none(),
            "no tmux"
        );
        eprintln!("skipped: no tmux");
        return;
    }
    let (fleet, _line) = Fleet::start();
    std::fs::create_dir_all(fleet.path("near/cfg")).unwrap();
    std::fs::write(
        fleet.path("near/cfg/fleet.toml"),
        "mux = \"tmux\"\nsession = \"s\"\n",
    )
    .unwrap();
    // SAFETY: getuid only reads.
    let uid = unsafe { libc::getuid() };
    let server = format!("t/tmux-{uid}/agent-fleet-{}", fleet.instance("near"));
    fleet.watch.tmux(&fleet.path(&server));
    let window = ["-x", "100", "-y", "30", "sleep 900"];
    fleet.tmux(
        "near",
        &[&["new-session", "-d", "-s", "s"][..], &window].concat(),
    );
    let host = || {
        let mut host = fleet.command("near");
        host.env("AGENT_FLEET_HOME", fleet.path("hub/data"))
            .args(["host", "--session", "s", "--host-name", "near"])
            .args(["--hub", &format!("http://{}", fleet.addr), "--token-file"])
            .arg(fleet.path("hub/data/token"))
            .stdout(Stdio::null())
            .stderr(fleet.log("near"));
        let child = host.spawn().unwrap();
        fleet.watch.process(child.id());
        child
    };
    let started = Instant::now();
    let mut running = host();
    let pid = format!("\"pid\":{},", running.id());
    fleet.until("the host says its name", || {
        let said = std::fs::read_to_string(fleet.path("hub/data/host-here.json")).ok()?;
        said.contains(&pid).then_some(())
    });
    eprintln!("said its name {:?} after its start", started.elapsed());

    const BOSS: &str = "agent:near/s/boss";
    fleet.agent("near", "boss");
    let role = json!({
        "id": "01ARZ3NDEKTSV4RRFFQ69G5FA2", "v": 1, "ts": "2030-01-01T00:00:00Z",
        "actor": {"kind": "agent", "id": BOSS}, "project": "p", "type": "agent.role",
        "data": {"agent": BOSS, "level": "domain-lead", "domain": "here"},
    });
    let here = || {
        let seat = fleet.seat(BOSS)?;
        (seat["remote"].is_null() && seat["reason"].is_null()).then_some(())
    };
    fleet.until("its pane is this machine's", || {
        let (status, _) = fleet.http("POST", "/events", &fleet.token(), &role.to_string());
        (status == 200).then(here)?
    });

    let typed = async |word: &str| {
        let mut seen = view_of(&fleet, BOSS).await;
        screen(&mut seen, "ready-to-be-read").await;
        let said = json!({"type": "text", "text": word, "n": 1}).to_string();
        seen.send(Message::Text(said.into())).await.unwrap();
        fleet.until("the pane got it", || {
            let got = std::fs::read_to_string(fleet.path("got-boss")).ok()?;
            got.contains(word).then_some(())
        });
        seen
    };
    let mut open = typed("first").await;

    running.kill().unwrap();
    running.wait().unwrap();
    let end = loop {
        let said = next(&mut open).await.expect("closed with no word");
        if said["type"] == "gone" {
            break said;
        }
    };
    let why = end["reason"].as_str().unwrap();
    assert!(why.contains("another computer"), "{end}");
    assert!(end["final"].is_null(), "{end}");
    fleet.until("another computer", || {
        fleet.seat(BOSS).filter(|s| s["remote"] == true)
    });

    let mut running = host();
    fleet.until("it is back", here);
    typed("second").await;

    // The hub's service is stopped: a page that gave its name hears up to where all is settled.
    let mut page = view_of(&fleet, BOSS).await;
    let beat = message(&mut page, "beat").await["at"].clone();
    let name = json!({"type": "name", "name": "tab", "sent": 0, "ended": 0});
    let third = json!({"type": "text", "text": "third", "n": 1, "beat": beat, "after": 0});
    page.send(Message::Text(name.to_string().into()))
        .await
        .unwrap();
    assert_eq!(message(&mut page, "named").await["on"], true);
    page.send(Message::Text(third.to_string().into()))
        .await
        .unwrap();
    assert_eq!(message(&mut page, "typed").await["n"], 1);
    let pid = std::fs::read_to_string(fleet.path("hub.pid")).unwrap();
    // SAFETY: a signal to the hub this test started and still holds as its child.
    let signal = |s| assert_eq!(unsafe { libc::kill(pid.parse().unwrap(), s) }, 0);
    // It ignored that one as it started, and does still.
    signal(libc::SIGINT);
    tokio::time::sleep(Duration::from_secs(1)).await;
    let probe = json!({"type": "probe", "n": 9}).to_string();
    page.send(Message::Text(probe.into())).await.unwrap();
    assert_eq!(message(&mut page, "probed").await["n"], 9);
    signal(libc::SIGTERM);
    assert_eq!(message(&mut page, "last").await["n"], 1);
    while next(&mut page).await.is_some() {}
    fleet.until("the hub is gone", || {
        TcpStream::connect(&fleet.addr).is_err().then_some(())
    });
    running.kill().unwrap();
    running.wait().unwrap();
}
