//! The phone against the built hub, all on loopback: pairing, the board through the forwarder,
//! two hubs, and each refusal. It wants the fleet's binary: `cargo build` at the root first, or
//! name one in `AGENT_FLEET_BIN`.

use std::io::{Read as _, Write as _};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use agent_fleet_phone::{Failure, Forwarder, Hubs, PairError, PairLink};
use keyring_core::api::CredentialStoreApi as _;

const PATIENCE: Duration = Duration::from_secs(30);

fn binary() -> PathBuf {
    let built = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/debug/agent-fleet");
    let path = std::env::var_os("AGENT_FLEET_BIN").map_or(built, PathBuf::from);
    assert!(
        path.is_file(),
        "no agent-fleet at {}: `cargo build` at the repository root, or set AGENT_FLEET_BIN",
        path.display()
    );
    path
}

fn free_address() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.local_addr().unwrap().to_string()
}

/// A scratch hub with a home of its own, killed when the test ends.
struct Scratch {
    child: Child,
    board: String,
    phones: String,
    home: tempfile::TempDir,
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn start(home: &Path, board: &str) -> Child {
    let mut cmd = Command::new(binary());
    // Nothing of a fleet the test may run under.
    for (name, _) in std::env::vars_os() {
        let name = name.to_string_lossy().into_owned();
        if ["AGENT_FLEET_", "HERDR_", "TMUX"]
            .iter()
            .any(|p| name.starts_with(p))
        {
            cmd.env_remove(name);
        }
    }
    cmd.args(["--host-name", "h", "hub", "--listen", board])
        .env("HOME", home)
        .env("XDG_DATA_HOME", home.join("data"))
        .env("XDG_CONFIG_HOME", home.join("config"))
        .env("AGENT_FLEET_CONFIG_DIR", home.join("machine"))
        .env("AGENT_FLEET_HERDR", "false")
        .env("AGENT_FLEET_ORCA", "false")
        .stdout(Stdio::null())
        .spawn()
        .unwrap()
}

fn wait_for(address: &str) {
    let until = Instant::now() + PATIENCE;
    while TcpStream::connect(address).is_err() {
        assert!(
            Instant::now() < until,
            "the hub never listened on {address}"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn scratch() -> Scratch {
    scratch_named(None)
}

/// A scratch hub whose pairing links name `address` instead of where it listens.
fn scratch_named(address: Option<&str>) -> Scratch {
    let home = tempfile::tempdir().unwrap();
    let (board, phones) = (free_address(), free_address());
    std::fs::create_dir_all(home.path().join("machine")).unwrap();
    std::fs::write(
        home.path().join("machine/fleet.toml"),
        format!(
            "[phones]\nlisten = \"{phones}\"\n{}",
            address.map_or(String::new(), |a| format!("address = \"{a}\"\n"))
        ),
    )
    .unwrap();
    let child = start(home.path(), &board);
    wait_for(&board);
    wait_for(&phones);
    Scratch {
        child,
        board,
        phones,
        home,
    }
}

impl Scratch {
    /// The operator's request to the board's port, with the shared token.
    fn operator(&self, path: &str, body: &str) -> String {
        let token = find_token(self.home.path());
        let mut conn = TcpStream::connect(&self.board).unwrap();
        conn.set_read_timeout(Some(PATIENCE)).unwrap();
        write!(
            conn,
            "POST {path} HTTP/1.1\r\nHost: {}\r\nAuthorization: Bearer {token}\r\n\
             Content-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            self.board,
            body.len()
        )
        .unwrap();
        let mut answer = String::new();
        conn.read_to_string(&mut answer).unwrap();
        let (head, body) = answer.split_once("\r\n\r\n").unwrap();
        assert!(head.starts_with("HTTP/1.1 200"), "{path}: {answer}");
        body.to_owned()
    }

    /// The link `agent-fleet pair` would print.
    fn link(&self) -> String {
        let made: serde_json::Value =
            serde_json::from_str(&self.operator("/phones/pair", "{}")).unwrap();
        made["link"].as_str().unwrap().to_owned()
    }

    fn remove(&self, name: &str) {
        let body = serde_json::json!({ "name": name }).to_string();
        let said = self.operator("/phones/remove", &body);
        assert!(said.contains("true"), "{said}");
    }

    fn restart(&mut self) {
        self.child.kill().unwrap();
        self.child.wait().unwrap();
        self.child = start(self.home.path(), &self.board);
        wait_for(&self.phones);
    }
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
                return token.trim().to_owned();
            }
        }
    }
    panic!("the hub made no token");
}

fn phone() -> Hubs {
    let store = keyring_core::mock::Store::new().unwrap();
    Hubs::new(store.build("agent-fleet", "hubs", None).unwrap())
}

fn read_link(text: &str) -> PairLink {
    text.parse().unwrap()
}

/// What the web view gets for `GET path` once it holds the cookie.
fn through(forwarder: &Forwarder, path: &str) -> String {
    let origin = forwarder.origin();
    let host = origin.strip_prefix("http://").unwrap();
    let get = |path: &str, more: &str| {
        let mut conn = TcpStream::connect(host).unwrap();
        conn.set_read_timeout(Some(PATIENCE)).unwrap();
        write!(
            conn,
            "GET {path} HTTP/1.1\r\nHost: {host}\r\n{more}Connection: close\r\n\r\n"
        )
        .unwrap();
        let mut answer = Vec::new();
        conn.read_to_end(&mut answer).unwrap();
        String::from_utf8_lossy(&answer).into_owned()
    };
    let url = forwarder.launch_url();
    let launched = get(url.strip_prefix(&origin).unwrap(), "");
    let cookie = launched
        .lines()
        .find_map(|l| l.strip_prefix("Set-Cookie: "))
        .and_then(|l| l.split(';').next())
        .expect(&launched);
    get(path, &format!("Cookie: {cookie}\r\n"))
}

#[tokio::test(flavor = "multi_thread")]
async fn a_phone_pairs_with_two_hubs_and_reads_their_boards() {
    let (one, two) = (scratch(), scratch());
    let phone = phone();
    // The hub may name itself already: one name, ours.
    let link = one.link();
    let unnamed: Vec<_> = link
        .split('&')
        .filter(|p| !p.starts_with("name="))
        .collect();
    let named = format!("{}&name=demo-hub", unnamed.join("&"));
    let first = phone.pair(&read_link(&named), "pocket").await.unwrap();
    assert_eq!(first.name.as_deref(), Some("demo-hub"));
    let second = phone.pair(&read_link(&two.link()), "pocket").await.unwrap();
    assert_eq!(first.address, one.phones);
    assert_eq!(phone.list().unwrap(), [first.clone(), second.clone()]);
    for hub in [&first, &second] {
        assert_eq!(phone.probe(&hub.id).await, Ok(Some(Ok(()))));
        let forwarder = phone.forward(&hub.id).await.unwrap().unwrap();
        let page = through(&forwarder, "/");
        assert!(page.starts_with("HTTP/1.1 200"), "{page:.300}");
        let board = through(&forwarder, "/board");
        assert!(board.starts_with("HTTP/1.1 200"), "{board:.300}");
        // What is not the phone's stays closed through the forwarder too.
        let events = through(&forwarder, "/events");
        assert!(events.starts_with("HTTP/1.1 404"), "{events:.300}");
    }
    // Forgotten on the phone: the other one stays.
    assert_eq!(phone.forget(&first.id), Ok(true));
    assert_eq!(phone.list().unwrap(), [second]);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_used_code_a_removed_phone_and_a_stopped_hub_are_each_refused() {
    let mut hub = scratch();
    let phone = phone();
    let link = hub.link();
    let paired = phone.pair(&read_link(&link), "pocket").await.unwrap();

    // The code is used: neither this phone's new key nor another phone gets in with it.
    let other = self::phone();
    let used = other.pair(&read_link(&link), "thief").await;
    assert_eq!(used, Err(PairError::Hub(Failure::Refused)));
    assert_eq!(other.list().unwrap(), []);

    // A link with another hub key: what answers there is not believed.
    let (start, rest) = link.split_once("&k=").unwrap();
    let (_, code) = rest.split_once("&c=").unwrap();
    let forged = format!("{start}&k={}&c={code}", "1".repeat(64));
    let wrong = other.pair(&read_link(&forged), "lost").await;
    assert_eq!(wrong, Err(PairError::Hub(Failure::NotThisHub)));

    // The phone's key survives a restart of the hub.
    hub.restart();
    assert_eq!(phone.probe(&paired.id).await, Ok(Some(Ok(()))));

    let forwarder = phone.forward(&paired.id).await.unwrap().unwrap();
    hub.remove("pocket");
    assert_eq!(
        phone.probe(&paired.id).await,
        Ok(Some(Err(Failure::Refused)))
    );
    let said = through(&forwarder, "/board");
    assert!(said.starts_with("HTTP/1.1 401"), "{said:.300}");

    hub.child.kill().unwrap();
    hub.child.wait().unwrap();
    assert_eq!(
        phone.probe(&paired.id).await,
        Ok(Some(Err(Failure::Unreachable)))
    );
    let said = through(&forwarder, "/board");
    assert!(said.starts_with("HTTP/1.1 503"), "{said:.300}");
}

/// A relay to `to` that passes the hub's bytes on at `rate` bytes a second, as a far phone's
/// link does, in pieces the size a tunnel's packets have.
fn slow_link(listener: TcpListener, to: String, rate: u64) {
    std::thread::spawn(move || {
        for near in listener.incoming().flatten() {
            let far = TcpStream::connect(&to).unwrap();
            let (mut near_in, mut far_out) = (near.try_clone().unwrap(), far.try_clone().unwrap());
            std::thread::spawn(move || {
                let _ = std::io::copy(&mut near_in, &mut far_out);
                let _ = far_out.shutdown(std::net::Shutdown::Write);
            });
            let (mut far_in, mut near_out) = (far, near);
            std::thread::spawn(move || {
                let mut piece = [0; 1200];
                while let Ok(n @ 1..) = far_in.read(&mut piece) {
                    std::thread::sleep(Duration::from_micros(n as u64 * 1_000_000 / rate));
                    if near_out.write_all(&piece[..n]).is_err() {
                        break;
                    }
                }
                let _ = near_out.shutdown(std::net::Shutdown::Write);
            });
        }
    });
}

/// One response off a connection that stays open: its head and its whole body.
fn response(conn: &mut TcpStream) -> (String, Vec<u8>) {
    let mut got = Vec::new();
    let mut some = [0; 65536];
    loop {
        if let Some(end) = got.windows(4).position(|w| w == b"\r\n\r\n") {
            let head = String::from_utf8_lossy(&got[..end]).to_lowercase();
            let length: usize = head
                .lines()
                .find_map(|l| l.strip_prefix("content-length: "))
                .map_or(0, |n| n.parse().unwrap());
            if got.len() >= end + 4 + length {
                return (head, got.split_off(end + 4));
            }
        }
        let n = conn.read(&mut some).unwrap();
        assert!(n > 0, "the connection ended after {} bytes", got.len());
        got.extend_from_slice(&some[..n]);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn the_whole_page_arrives_over_a_slow_link() {
    let front = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = front.local_addr().unwrap().to_string();
    let hub = scratch_named(Some(&address));
    slow_link(front, hub.phones.clone(), 400_000);
    let phone = phone();
    let paired = phone.pair(&read_link(&hub.link()), "pocket").await.unwrap();
    let forwarder = phone.forward(&paired.id).await.unwrap().unwrap();
    let origin = forwarder.origin();
    let host = origin.strip_prefix("http://").unwrap().to_owned();
    let url = forwarder.launch_url();
    let connect = || {
        let conn = TcpStream::connect(&host).unwrap();
        conn.set_read_timeout(Some(PATIENCE)).unwrap();
        conn
    };
    let mut launch = connect();
    let path = url.strip_prefix(&origin).unwrap();
    write!(launch, "GET {path} HTTP/1.1\r\nHost: {host}\r\n\r\n").unwrap();
    let (head, _) = response(&mut launch);
    let cookie = head
        .lines()
        .find_map(|l| l.strip_prefix("set-cookie: "))
        .and_then(|l| l.split(';').next())
        .unwrap()
        .to_owned();
    // As a web view asks: the connection stays open, for the next request too.
    for gzip in ["gzip", "identity"] {
        let mut conn = connect();
        for path in ["/", "/board", "/board/term.js"] {
            let began = Instant::now();
            write!(
                conn,
                "GET {path} HTTP/1.1\r\nHost: {host}\r\nCookie: {cookie}\r\n\
                 Accept-Encoding: {gzip}\r\n\r\n"
            )
            .unwrap();
            let (head, body) = response(&mut conn);
            assert!(head.starts_with("http/1.1 200"), "{path}: {head}");
            println!(
                "{path} {gzip}: {} bytes in {:?}",
                body.len(),
                began.elapsed()
            );
        }
    }
}
