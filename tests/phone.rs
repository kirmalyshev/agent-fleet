//! A phone against the built binary, all on loopback (#1853): a scratch hub with `[phones]`,
//! `pair`, the handshake, the board, a pane typed into, and `devices remove` ending it.

mod common;

use std::collections::VecDeque;
use std::io::{BufRead as _, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::os::fd::{FromRawFd, OwnedFd};
use std::os::unix::net::UnixListener;
use std::os::unix::process::CommandExt as _;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use common::{HubSocket, write_script};
use serde_json::{Value, json};
use snow::{Builder, Keypair, StatelessTransportState};
use tokio_tungstenite::tungstenite::{self, Message, client::IntoClientRequest as _};

const PATTERN: &str = "Noise_XK_25519_ChaChaPoly_BLAKE2s";
const PROLOGUE: &[u8] = b"agent-fleet-phone/1";
const MAX_MESSAGE: usize = 65535;
const TAG: usize = 16;
const LEAD: &str = "agent:h/s/pay";
const PATIENCE: Duration = Duration::from_secs(30);

/// The binary with this test's own home, and nothing of a fleet the test may run under.
fn fleet(home: &Path) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_agent-fleet"));
    for (name, _) in std::env::vars_os() {
        let name = name.to_string_lossy().into_owned();
        let ours = ["AGENT_FLEET_", "HERDR_", "TMUX"];
        if ours.iter().any(|p| name.starts_with(p)) {
            cmd.env_remove(name);
        }
    }
    cmd.env("HOME", home)
        .env("XDG_DATA_HOME", home.join("data"))
        .env("XDG_CONFIG_HOME", home.join("config"))
        .env("AGENT_FLEET_CONFIG_DIR", home.join("machine"));
    cmd
}

/// Killed when the test ends, however it ends.
struct Kill(Child);

impl Drop for Kill {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// A terminal of 80 by 24: the master's end, and the one a program is given.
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

/// What runs in the pane: the hub reads the pane's size off this process's terminal.
fn shell_in(slave: &OwnedFd) -> Kill {
    let mut cmd = Command::new("sleep");
    cmd.arg("600")
        .stdin(slave.try_clone().unwrap())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    // SAFETY: setsid and ioctl alone between fork and exec.
    unsafe {
        cmd.pre_exec(|| {
            if libc::setsid() == -1 || libc::ioctl(0, libc::TIOCSCTTY as _, 0) == -1 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    Kill(cmd.spawn().unwrap())
}

type Calls = Arc<Mutex<Vec<(String, Value)>>>;

/// herdr's socket, one request a connection, with one agent in one pane.
fn serve_mux(listener: UnixListener, shell: u32, calls: Calls) {
    std::thread::spawn(move || {
        for conn in listener.incoming().flatten() {
            let mut line = String::new();
            if BufReader::new(&conn).read_line(&mut line).is_err() {
                continue;
            }
            let Ok(req) = serde_json::from_str::<Value>(&line) else {
                continue;
            };
            let method = req["method"].as_str().unwrap_or_default().to_string();
            let result = match method.as_str() {
                "pane.process_info" => json!({ "process_info": { "shell_pid": shell } }),
                "agent.get" => json!({ "agent": { "agent": "claude", "name": "pay" } }),
                _ => {
                    let params = req["params"].clone();
                    calls.lock().unwrap().push((method, params));
                    json!({})
                }
            };
            let _ = writeln!(&conn, "{}", json!({ "result": result }));
        }
    });
}

/// `POST path` with the shared token, to the board's own port.
fn post(addr: &str, token: &str, path: &str, body: &Value) -> Value {
    let mut conn = TcpStream::connect(addr).unwrap();
    conn.set_read_timeout(Some(PATIENCE)).unwrap();
    let body = body.to_string();
    write!(
        conn,
        "POST {path} HTTP/1.1\r\nHost: {addr}\r\nAuthorization: Bearer {token}\r\n\
         Content-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )
    .unwrap();
    let mut answer = String::new();
    conn.read_to_string(&mut answer).unwrap();
    let (head, body) = answer.split_once("\r\n\r\n").unwrap();
    assert!(head.starts_with("HTTP/1.1 200"), "{path}: {answer}");
    serde_json::from_str(body).unwrap_or_default()
}

/// The link `pair` prints. Under an agent's process it refuses, as it should; a test run by an
/// agent then asks the scratch hub itself, as `pair` does.
fn pair(home: &Path, addr: &str, token: &str) -> String {
    let (mut master, slave) = terminal();
    let mut child = fleet(home)
        .args(["--hub", &format!("http://{addr}"), "pair"])
        .stdin(slave.try_clone().unwrap())
        .stdout(slave.try_clone().unwrap())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    drop(slave);
    // Drained while it runs: a QR code outgrows a terminal's buffer.
    let printed = Arc::new(Mutex::new(Vec::new()));
    let into = printed.clone();
    std::thread::spawn(move || {
        let mut chunk = [0; 4096];
        // Ends with an error once the program's end is closed.
        while let Ok(n @ 1..) = master.read(&mut chunk) {
            into.lock().unwrap().extend_from_slice(&chunk[..n]);
        }
    });
    let status = child.wait().unwrap();
    let mut said = String::new();
    child
        .stderr
        .take()
        .unwrap()
        .read_to_string(&mut said)
        .unwrap();
    if !status.success() {
        assert!(said.contains("in a terminal of your own"), "{said}");
        assert!(
            std::env::var_os("CI").is_none(),
            "no agent is above CI: {said}"
        );
        let made = post(addr, token, "/phones/pair", &json!({}));
        return made["link"].as_str().unwrap().to_string();
    }
    let until = Instant::now() + PATIENCE;
    loop {
        let out = String::from_utf8_lossy(&printed.lock().unwrap()).into_owned();
        if out.contains("show it to nobody.") {
            let link = out.lines().find(|l| l.starts_with("agentfleet://"));
            return link.expect(&out).trim().to_string();
        }
        assert!(Instant::now() < until, "pair printed no link: {out}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn unhex(hex: &str) -> Vec<u8> {
    (0..hex.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&hex[i..i + 2], 16).unwrap())
        .collect()
}

fn send(wire: &mut TcpStream, message: &[u8]) -> std::io::Result<()> {
    let length = u16::try_from(message.len()).unwrap();
    wire.write_all(&length.to_be_bytes())?;
    wire.write_all(message)
}

fn receive(wire: &mut TcpStream) -> std::io::Result<Vec<u8>> {
    let mut length = [0; 2];
    wire.read_exact(&mut length)?;
    let mut message = vec![0; usize::from(u16::from_be_bytes(length))];
    wire.read_exact(&mut message)?;
    Ok(message)
}

/// The phone's side of one connection: plain bytes in and out, Noise on the wire.
struct Tunnel {
    wire: TcpStream,
    noise: StatelessTransportState,
    sent: u64,
    got: u64,
    unread: VecDeque<u8>,
}

impl Tunnel {
    /// An error when the hub does not let this key in.
    fn open(addr: &str, hub_key: &[u8], key: &Keypair, payload: &[u8]) -> std::io::Result<Tunnel> {
        let other = std::io::Error::other;
        let mut noise = Builder::new(PATTERN.parse().unwrap())
            .prologue(PROLOGUE)
            .and_then(|b| b.local_private_key(&key.private))
            .and_then(|b| b.remote_public_key(hub_key))
            .and_then(|b| b.build_initiator())
            .map_err(other)?;
        let mut wire = TcpStream::connect(addr)?;
        wire.set_read_timeout(Some(PATIENCE))?;
        let mut out = vec![0; MAX_MESSAGE];
        let n = noise.write_message(&[], &mut out).map_err(other)?;
        send(&mut wire, &out[..n])?;
        let second = receive(&mut wire)?;
        let mut clear = vec![0; MAX_MESSAGE];
        noise.read_message(&second, &mut clear).map_err(other)?;
        let n = noise.write_message(payload, &mut out).map_err(other)?;
        send(&mut wire, &out[..n])?;
        let mut tunnel = Tunnel {
            wire,
            noise: noise.into_stateless_transport_mode().map_err(other)?,
            sent: 0,
            got: 0,
            unread: VecDeque::new(),
        };
        // The hub's first message says the phone is in.
        let admitted = tunnel.message()?;
        assert!(admitted.is_empty());
        Ok(tunnel)
    }

    fn message(&mut self) -> std::io::Result<Vec<u8>> {
        let sealed = receive(&mut self.wire)?;
        let mut clear = vec![0; MAX_MESSAGE];
        let n = self
            .noise
            .read_message(self.got, &sealed, &mut clear)
            .map_err(std::io::Error::other)?;
        self.got += 1;
        clear.truncate(n);
        Ok(clear)
    }

    /// The whole answer to `GET path`, on a connection of its own.
    fn get(mut self, path: &str) -> String {
        write!(
            self,
            "GET {path} HTTP/1.1\r\nHost: hub\r\nConnection: close\r\n\r\n"
        )
        .unwrap();
        let mut answer = Vec::new();
        self.read_to_end(&mut answer).unwrap();
        String::from_utf8_lossy(&answer).into_owned()
    }
}

impl Read for Tunnel {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        while self.unread.is_empty() {
            match self.message() {
                Ok(clear) => self.unread.extend(clear),
                Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => return Ok(0),
                Err(e) => return Err(e),
            }
        }
        self.unread.read(buf)
    }
}

impl Write for Tunnel {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        let n = buf.len().min(MAX_MESSAGE - TAG);
        let mut sealed = vec![0; MAX_MESSAGE];
        let len = self
            .noise
            .write_message(self.sent, &buf[..n], &mut sealed)
            .map_err(std::io::Error::other)?;
        self.sent += 1;
        send(&mut self.wire, &sealed[..len])?;
        Ok(n)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.wire.flush()
    }
}

/// The next message of the pane that satisfies `wanted`.
fn until(ws: &mut tungstenite::WebSocket<Tunnel>, wanted: impl Fn(&Value) -> bool) -> Value {
    let started = Instant::now();
    loop {
        assert!(started.elapsed() < PATIENCE, "the pane never said it");
        if let Message::Text(text) = ws.read().unwrap() {
            let said: Value = serde_json::from_str(&text).unwrap_or_default();
            assert_ne!(said["type"], "gone", "{said}");
            assert_ne!(said["type"], "refused", "{said}");
            if wanted(&said) {
                return said;
            }
        }
    }
}

#[test]
fn a_phone_pairs_reads_the_board_types_into_a_pane_and_is_removed() {
    let home = tempfile::tempdir().unwrap();
    let home = home.path();

    // A herdr with one session: its socket here, its command a script.
    let sock = home.join("herdr.sock");
    let herdr = home.join("herdr");
    let sessions = json!({ "sessions": [
        { "name": "s", "running": true, "socket_path": sock },
    ] });
    write_script(
        &herdr,
        &format!(
            "#!/bin/sh\ncase \"$*\" in\n  'session list'*) echo '{sessions}' ;;\n  \
             *observe*) echo '{{\"type\":\"terminal.frame\"}}'; exec sleep 600 ;;\nesac\n"
        ),
    );
    let (_master, slave) = terminal();
    let shell = shell_in(&slave);
    let calls = Calls::default();
    serve_mux(
        UnixListener::bind(&sock).unwrap(),
        shell.0.id(),
        calls.clone(),
    );

    // The scratch hub. The phones' port is one that was free a moment ago.
    let phones = TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .to_string();
    std::fs::create_dir_all(home.join("machine")).unwrap();
    std::fs::write(
        home.join("machine/fleet.toml"),
        format!("[phones]\nlisten = \"{phones}\"\n"),
    )
    .unwrap();
    let socket = HubSocket::new();
    let addr = socket.addr.clone();
    let mut cmd = fleet(home);
    cmd.args(["--host-name", "h", "hub", "--listen", &addr])
        .env("AGENT_FLEET_HERDR", &herdr)
        .env("AGENT_FLEET_ORCA", "false");
    let _hub = Kill(socket.spawn(&mut cmd));

    // One domain lead up in that pane, as its host and itself would say.
    let token = find_token(home);
    let event = |actor: &str, kind: &str, ty: &str, data: Value| {
        let body = json!({
            "id": ulid::Ulid::new().to_string(), "v": 1, "ts": chrono::Utc::now(),
            "actor": { "kind": kind, "id": actor }, "project": "p",
            "type": ty, "data": data,
        });
        post(&addr, &token, "/events", &body);
    };
    let up = json!({
        "agent": LEAD, "host": "h", "kind": "claude", "state": "idle", "pane": "w1:p1",
    });
    event("host:h", "host", "agent.up", up);
    let role = json!({ "agent": LEAD, "level": "domain-lead", "domain": "payments" });
    event(LEAD, "agent", "agent.role", role);

    // Pair, and join with the link's key and code.
    let link = pair(home, &addr, &token);
    let part = |name: &str| {
        let (_, query) = link.split_once('?').unwrap();
        let found = query.split('&').find_map(|p| p.strip_prefix(name));
        found.expect(&link).to_string()
    };
    assert_eq!(part("a="), phones, "{link}");
    // No `[phones] name`: the host's.
    assert_eq!(part("name="), "h", "{link}");
    let (hub_key, code) = (unhex(&part("k=")), unhex(&part("c=")));
    let key = Builder::new(PATTERN.parse().unwrap())
        .generate_keypair()
        .unwrap();
    let invite = [&code[..], b"pocket"].concat();
    drop(Tunnel::open(&phones, &hub_key, &key, &invite).unwrap());
    // From here the key alone is the phone's right.
    let connect = || Tunnel::open(&phones, &hub_key, &key, &[]);

    let page = connect().unwrap().get("/");
    assert!(page.starts_with("HTTP/1.1 200"), "{page:.300}");
    let board = connect().unwrap().get("/board");
    assert!(board.starts_with("HTTP/1.1 200"), "{board:.300}");
    let panes = connect().unwrap().get("/board/panes");
    assert!(panes.contains(LEAD), "{panes}");

    let url = format!("ws://{phones}/board/pane?agent={LEAD}");
    let mut req = url.into_client_request().unwrap();
    let origin = format!("http://{phones}").parse().unwrap();
    req.headers_mut().insert("origin", origin);
    let protocol = "agent-fleet.pane".parse().unwrap();
    req.headers_mut().insert("sec-websocket-protocol", protocol);
    let (mut ws, _) = tungstenite::client(req, connect().unwrap()).unwrap();
    until(&mut ws, |said| said["type"] == "terminal.frame");
    let typed = json!({ "type": "text", "text": "hello", "n": 1 }).to_string();
    ws.send(Message::Text(typed.into())).unwrap();
    until(&mut ws, |said| said["type"] == "typed" && said["n"] == 1);
    let written = calls.lock().unwrap().clone();
    assert!(
        written
            .iter()
            .any(|(m, p)| m == "pane.send_text" && p["text"] == "hello"),
        "{written:?}"
    );

    // Removed: the open pane ends, and the key opens nothing.
    let removed = fleet(home)
        .args(["--hub", &format!("http://{addr}")])
        .args(["devices", "remove", "pocket"])
        .output()
        .unwrap();
    assert!(removed.status.success(), "{removed:?}");
    let started = Instant::now();
    loop {
        match ws.read() {
            Ok(Message::Close(_)) => break,
            Ok(_) => assert!(started.elapsed() < PATIENCE, "the pane stayed open"),
            Err(tungstenite::Error::Io(e))
                if matches!(
                    e.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                ) =>
            {
                panic!("the pane stayed open")
            }
            Err(_) => break,
        }
    }
    assert!(connect().is_err(), "a removed phone was let in");
}

/// The shared token the hub made under `dir`.
fn find_token(dir: &Path) -> String {
    let mut dirs = vec![dir.to_path_buf()];
    while let Some(d) = dirs.pop() {
        for entry in std::fs::read_dir(d).into_iter().flatten().flatten() {
            if entry.file_type().is_ok_and(|t| t.is_dir()) {
                dirs.push(entry.path());
            } else if entry.file_name() == "token" {
                let token = std::fs::read_to_string(entry.path()).unwrap();
                return token.trim().to_string();
            }
        }
    }
    panic!("the hub made no token");
}
