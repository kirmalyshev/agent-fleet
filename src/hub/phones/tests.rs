//! The port as a phone meets it, over loopback: a test for each refusal.

use axum::routing::get;

use std::sync::{Arc, Mutex};

use super::*;

struct Hub {
    addr: SocketAddr,
    phones: Arc<Phones>,
    _dir: tempfile::TempDir,
    task: tokio::task::JoinHandle<Result<()>>,
}

impl Drop for Hub {
    fn drop(&mut self) {
        self.task.abort();
    }
}

async fn hub(limits: Limits) -> Hub {
    let dir = tempfile::tempdir().unwrap();
    let phones = Phones::open(dir.path()).unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let app = Router::new().route("/ping", get(|| async { "pong" }));
    let task = tokio::spawn(serve(listener, phones.clone(), app, limits));
    Hub {
        addr,
        phones,
        _dir: dir,
        task,
    }
}

fn phone_key() -> snow::Keypair {
    Builder::new(PATTERN.parse().unwrap())
        .generate_keypair()
        .unwrap()
}

/// A connection that passed, from the phone's side.
struct Phone {
    wire: TcpStream,
    noise: StatelessTransportState,
    sent: u64,
    got: u64,
}

impl Phone {
    async fn write(&mut self, clear: &[u8]) -> Result<()> {
        let mut sealed = vec![0; MAX_MESSAGE];
        let n = self.noise.write_message(self.sent, clear, &mut sealed)?;
        self.sent += 1;
        send(&mut self.wire, &sealed[..n]).await
    }

    async fn read(&mut self) -> Result<Vec<u8>> {
        let sealed = receive(&mut self.wire, MAX_MESSAGE).await?;
        let mut clear = vec![0; MAX_MESSAGE];
        let n = self.noise.read_message(self.got, &sealed, &mut clear)?;
        self.got += 1;
        clear.truncate(n);
        Ok(clear)
    }

    /// The status line and body of `GET path` on this connection, which stays open.
    async fn get(&mut self, path: &str) -> String {
        let request = format!("GET {path} HTTP/1.1\r\nHost: hub\r\n\r\n");
        self.write(request.as_bytes()).await.unwrap();
        let mut answer = String::new();
        while !answer.contains("\r\n\r\n")
            || (answer.contains(" 200 ") && !answer.ends_with("pong"))
        {
            answer += std::str::from_utf8(&self.read().await.unwrap()).unwrap();
        }
        answer
    }
}

/// The phone's side of the handshake. `hub_public` is what the phone believes the hub's key is.
async fn connect(
    addr: SocketAddr,
    hub_public: &[u8],
    prologue: &[u8],
    key: &snow::Keypair,
    payload: &[u8],
) -> Result<Phone> {
    let mut noise = Builder::new(PATTERN.parse()?)
        .prologue(prologue)?
        .local_private_key(&key.private)?
        .remote_public_key(hub_public)?
        .build_initiator()?;
    let mut wire = TcpStream::connect(addr).await?;
    let mut out = [0; MAX_HANDSHAKE];
    let n = noise.write_message(&[], &mut out)?;
    send(&mut wire, &out[..n]).await?;
    let mut clear = [0; MAX_HANDSHAKE];
    let second = receive(&mut wire, MAX_HANDSHAKE).await?;
    noise.read_message(&second, &mut clear)?;
    let n = noise.write_message(payload, &mut out)?;
    send(&mut wire, &out[..n]).await?;
    let mut phone = Phone {
        wire,
        noise: noise.into_stateless_transport_mode()?,
        sent: 0,
        got: 0,
    };
    let welcome = phone.read().await?;
    assert!(welcome.is_empty());
    Ok(phone)
}

async fn join(hub: &Hub, key: &snow::Keypair, payload: &[u8]) -> Result<Phone> {
    connect(hub.addr, &hub.phones.public_key(), PROLOGUE, key, payload).await
}

fn code_of(hub: &Hub, now: Moment) -> [u8; store::CODE_LEN] {
    match hub.phones.offer(now).unwrap() {
        store::Offered::Code(code) => code,
        store::Offered::Paused => panic!("paused"),
    }
}

/// A payload that pairs: a fresh code and a name.
fn invite(hub: &Hub, name: &str) -> Vec<u8> {
    let code = code_of(hub, Moment::now());
    [&code[..], name.as_bytes()].concat()
}

/// The hub ends the connection, and what it wrote first.
async fn until_closed(wire: &mut TcpStream) -> Vec<u8> {
    let mut got = Vec::new();
    let read = tokio::time::timeout(Duration::from_secs(5), wire.read_to_end(&mut got));
    // A reset is an end too: the hub closed with our bytes unread.
    let _ = read.await.expect("the hub closes the connection");
    got
}

async fn answer_to(hub: &Hub, bytes: &[u8]) -> Vec<u8> {
    let mut wire = TcpStream::connect(hub.addr).await.unwrap();
    wire.write_all(bytes).await.unwrap();
    until_closed(&mut wire).await
}

/// A first message as a phone that believes `hub_public` writes it, framed.
fn first_message(hub_public: &[u8], prologue: &[u8]) -> Vec<u8> {
    let key = phone_key();
    let mut noise = Builder::new(PATTERN.parse().unwrap())
        .prologue(prologue)
        .unwrap()
        .local_private_key(&key.private)
        .unwrap()
        .remote_public_key(hub_public)
        .unwrap()
        .build_initiator()
        .unwrap();
    let mut out = [0; MAX_HANDSHAKE];
    let n = noise.write_message(&[], &mut out).unwrap();
    [&(n as u16).to_be_bytes()[..], &out[..n]].concat()
}

#[tokio::test]
async fn a_paired_phone_passes_and_reaches_the_router() {
    let hub = hub(Limits::default()).await;
    let key = phone_key();
    let mut phone = join(&hub, &key, &invite(&hub, "pocket")).await.unwrap();
    assert!(phone.get("/ping").await.ends_with("pong"));
    // Again, without a code.
    let mut phone = join(&hub, &key, &[]).await.unwrap();
    assert!(phone.get("/ping").await.ends_with("pong"));
    // A large request and answer go in frames.
    let long = format!("/ping?{}", "x".repeat(40_000));
    assert!(phone.get(&long).await.ends_with("pong"));
}

/// The hub's state and events are not behind this port.
#[tokio::test]
async fn a_route_the_port_does_not_have_is_not_there() {
    let hub = hub(Limits::default()).await;
    let mut phone = join(&hub, &phone_key(), &invite(&hub, "pocket"))
        .await
        .unwrap();
    for path in [
        "/state",
        "/events",
        "/board",
        "/ui/code",
        "/ui/sign-in",
        "/ui/fleet",
    ] {
        assert!(phone.get(path).await.starts_with("HTTP/1.1 404"), "{path}");
    }
}

#[tokio::test]
async fn without_the_hubs_key_not_a_byte_comes_back() {
    let hub = hub(Limits::default()).await;
    let stranger = phone_key();
    let http = b"GET /board HTTP/1.1\r\n\r\n".to_vec();
    // Noise made for another hub's key, and for this hub by another protocol version.
    let wrong_key = first_message(&stranger.public, PROLOGUE);
    let wrong_version = first_message(&hub.phones.public_key(), b"agent-fleet-phone/0");
    let empty = vec![0, 0];
    for sent in [wrong_key, wrong_version, empty, http] {
        assert_eq!(answer_to(&hub, &sent).await, b"");
    }
}

#[tokio::test]
async fn a_long_handshake_frame_is_refused_unread() {
    let hub = hub(Limits::default()).await;
    let length = (MAX_HANDSHAKE as u16 + 1).to_be_bytes();
    assert_eq!(answer_to(&hub, &length).await, b"");
}

#[tokio::test]
async fn an_unknown_phone_without_a_code_is_refused() {
    let hub = hub(Limits::default()).await;
    // Also while a code is open.
    let _ = invite(&hub, "pocket");
    assert!(join(&hub, &phone_key(), &[]).await.is_err());
    assert!(hub.phones.devices().is_empty());
}

#[tokio::test]
async fn another_key_than_the_paired_one_is_refused() {
    let hub = hub(Limits::default()).await;
    join(&hub, &phone_key(), &invite(&hub, "pocket"))
        .await
        .unwrap();
    assert!(join(&hub, &phone_key(), &[]).await.is_err());
}

#[tokio::test]
async fn a_used_code_is_refused() {
    let hub = hub(Limits::default()).await;
    let code = invite(&hub, "pocket");
    join(&hub, &phone_key(), &code).await.unwrap();
    assert!(join(&hub, &phone_key(), &code).await.is_err());
    assert_eq!(hub.phones.devices().len(), 1);
}

#[tokio::test]
async fn two_phones_with_one_code_at_once_pair_one() {
    let hub = hub(Limits::default()).await;
    let code = invite(&hub, "pocket");
    let (a, b) = (phone_key(), phone_key());
    let (a, b) = tokio::join!(join(&hub, &a, &code), join(&hub, &b, &code));
    assert!(a.is_ok() != b.is_ok());
    assert_eq!(hub.phones.devices().len(), 1);
}

#[tokio::test]
async fn an_expired_code_is_refused() {
    let hub = hub(Limits::default()).await;
    let then = Moment::now();
    // Made as if the machine's clocks stood eleven minutes earlier.
    let code = code_of(&hub, then);
    let late = then.after(Duration::from_secs(11 * 60));
    assert!(!hub.phones.admit([1; 32], &code, late));
    assert!(join(&hub, &phone_key(), &code).await.is_err());
}

#[tokio::test]
async fn after_too_many_wrong_codes_the_right_one_is_refused() {
    let hub = hub(Limits::default()).await;
    let paired = phone_key();
    join(&hub, &paired, &invite(&hub, "pocket")).await.unwrap();
    let code = invite(&hub, "second");
    for _ in 0..5 {
        assert!(join(&hub, &phone_key(), &[9; 20]).await.is_err());
    }
    assert!(join(&hub, &phone_key(), &code).await.is_err());
    // A paired phone goes on.
    join(&hub, &paired, &[]).await.unwrap();
}

#[tokio::test]
async fn removing_a_device_ends_its_open_connections_at_once() {
    let hub = hub(Limits::default()).await;
    let (gone, stays) = (phone_key(), phone_key());
    let mut a = join(&hub, &gone, &invite(&hub, "gone")).await.unwrap();
    let mut b = join(&hub, &stays, &invite(&hub, "stays")).await.unwrap();
    a.get("/ping").await;
    b.get("/ping").await;
    assert!(hub.phones.remove("gone").unwrap());
    assert_eq!(until_closed(&mut a.wire).await, b"");
    assert!(b.get("/ping").await.ends_with("pong"));
    assert!(join(&hub, &gone, &[]).await.is_err());
}

#[tokio::test]
async fn a_replayed_or_altered_frame_ends_the_connection() {
    let hub = hub(Limits::default()).await;
    let key = phone_key();
    join(&hub, &key, &invite(&hub, "pocket")).await.unwrap();
    // The same frame again: the counter has moved on.
    let mut phone = join(&hub, &key, &[]).await.unwrap();
    phone.get("/ping").await;
    phone.sent = 0;
    phone.write(b"GET /ping HTTP/1.1\r\n\r\n").await.unwrap();
    assert_eq!(until_closed(&mut phone.wire).await, b"");
    // Bytes nobody sealed.
    let mut phone = join(&hub, &key, &[]).await.unwrap();
    send(&mut phone.wire, &[0; 64]).await.unwrap();
    assert_eq!(until_closed(&mut phone.wire).await, b"");
}

#[tokio::test]
async fn a_handshake_that_stalls_is_dropped() {
    let hub = hub(Limits {
        handshake: Duration::from_millis(200),
        ..Limits::default()
    })
    .await;
    assert_eq!(answer_to(&hub, &[0]).await, b"");
}

#[tokio::test]
async fn silent_connections_do_not_keep_a_phone_out() {
    let hub = hub(Limits {
        pending: 1,
        // Long, so only the newcomer can end the silent one in time.
        handshake: Duration::from_secs(60),
        ..Limits::default()
    })
    .await;
    let mut silent = TcpStream::connect(hub.addr).await.unwrap();
    let mut phone = join(&hub, &phone_key(), &invite(&hub, "pocket"))
        .await
        .unwrap();
    assert!(phone.get("/ping").await.ends_with("pong"));
    assert_eq!(until_closed(&mut silent).await, b"");
}

#[tokio::test]
async fn a_connection_beyond_the_open_ones_is_closed() {
    let hub = hub(Limits {
        open: 1,
        ..Limits::default()
    })
    .await;
    let key = phone_key();
    let mut first = join(&hub, &key, &invite(&hub, "pocket")).await.unwrap();
    first.get("/ping").await;
    let mut second = join(&hub, &key, &[]).await.unwrap();
    assert_eq!(until_closed(&mut second.wire).await, b"");
}

#[tokio::test]
async fn a_connection_that_carries_nothing_is_ended() {
    let hub = hub(Limits {
        idle: Duration::from_millis(200),
        ..Limits::default()
    })
    .await;
    let mut phone = join(&hub, &phone_key(), &invite(&hub, "pocket"))
        .await
        .unwrap();
    assert_eq!(until_closed(&mut phone.wire).await, b"");
}

#[tokio::test]
async fn an_address_already_taken_is_bound_once_it_is_free() {
    let dir = tempfile::tempdir().unwrap();
    let held = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = held.local_addr().unwrap();
    let phones = Phones::open(dir.path()).unwrap();
    listen(addr, phones, Router::new(), Duration::from_millis(20));
    tokio::time::sleep(Duration::from_millis(100)).await;
    drop(held);
    // The port answers again, and as the phones' port: not a byte to a stranger.
    let mut wire = loop {
        match TcpStream::connect(addr).await {
            Ok(wire) => break wire,
            Err(_) => tokio::time::sleep(Duration::from_millis(20)).await,
        }
    };
    wire.write_all(&[0, 0]).await.unwrap();
    assert_eq!(until_closed(&mut wire).await, b"");
}

/// The look at each frame, without the removal's own notice.
#[tokio::test]
async fn a_frame_from_a_phone_no_longer_paired_goes_nowhere() {
    let hub = hub(Limits::default()).await;
    let key = phone_key();
    let mut phone = join(&hub, &key, &invite(&hub, "pocket")).await.unwrap();
    phone.get("/ping").await;
    let public = PublicKey::try_from(key.public.as_slice()).unwrap();
    hub.phones.forget_unannounced(&public);
    phone
        .write(b"GET /ping HTTP/1.1\r\nHost: hub\r\n\r\n")
        .await
        .unwrap();
    assert_eq!(until_closed(&mut phone.wire).await, b"");
}

#[test]
fn a_hub_with_no_name_of_its_own_goes_by_the_hosts_short_one() {
    assert_eq!(default_name("desk-1.example.lan"), "desk-1");
    assert_eq!(default_name("Büro &1"), "Bro1");
    assert_eq!(default_name(&"n".repeat(40)), "n".repeat(MAX_HUB_NAME));
    assert_eq!(default_name("…"), "");
}

/// The paths the board page asks with `useAsked` or `isSettled`, as the page's sources write them.
fn paths_the_page_asks() -> std::collections::BTreeSet<String> {
    fn read_all(dir: &Path, out: &mut String) {
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                read_all(&path, out);
            } else if matches!(
                path.extension().and_then(|e| e.to_str()),
                Some("ts" | "tsx")
            ) {
                out.push_str(&std::fs::read_to_string(&path).unwrap());
                out.push('\n');
            }
        }
    }
    let mut src = String::new();
    read_all(
        &Path::new(env!("CARGO_MANIFEST_DIR")).join("web/src"),
        &mut src,
    );
    src.lines()
        .filter(|l| l.contains("useAsked<") || l.contains("isSettled('"))
        .filter_map(|l| {
            // The call's first quoted path: `useAsked<Stats>('/stats?since=86400', …)`.
            let at = l.find("('/")? + 2;
            Some(l[at..].split(['?', '\'']).next().unwrap().to_string())
        })
        .collect()
}

/// A paired phone is answered every path the page asks, and a removed one is refused all of them.
#[tokio::test]
async fn the_page_asks_a_phone_has_and_a_removed_phone_has_not() {
    let mut asked = paths_the_page_asks();
    // The Stats card builds `/tokens?days=` from a template string, which the scan does not read.
    asked.insert("/tokens".to_string());
    for path in ["/stats", "/flow", "/did", "/disk", "/kept", "/board/panes"] {
        assert!(asked.contains(path), "the scan missed {path}: {asked:?}");
    }
    let shared: crate::hub::Shared = Arc::new(std::sync::Mutex::new(
        crate::hub::Hub::new(crate::store::Store::memory().unwrap()).unwrap(),
    ));
    let dir = tempfile::tempdir().unwrap();
    let (peer, phones) = test_peer(dir.path());
    let operator = crate::hub::Scope::Shared(Default::default());
    let app =
        phone_router(shared, operator).layer(axum::Extension(axum::extract::ConnectInfo(peer)));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

    let client = reqwest::Client::new();
    for path in &asked {
        let url = format!("http://{addr}{path}");
        let code = client.get(url).send().await.unwrap().status().as_u16();
        assert_eq!(code, 200, "{path} is not answered to a paired phone");
    }
    assert!(phones.remove("pocket").unwrap());
    for path in &asked {
        let url = format!("http://{addr}{path}");
        let code = client.get(url).send().await.unwrap().status().as_u16();
        assert_eq!(code, 401, "{path} answers a removed phone");
    }
}

/// #2192: a phone that may answer may take back and clear as well. `400` is the hub's own word
/// on ids it does not know: the route is there and the phone has the operator's right.
#[tokio::test]
async fn a_paired_phone_takes_back_and_clears() {
    let dir = tempfile::tempdir().unwrap();
    let phones = Phones::open(dir.path()).unwrap();
    let store = crate::store::Store::open(&dir.path().join("hub.db")).unwrap();
    let shared = Arc::new(Mutex::new(crate::hub::Hub::new(store).unwrap()));
    let app = phone_router(shared, crate::hub::Scope::Shared(Default::default()));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let task = tokio::spawn(serve(listener, phones.clone(), app, Limits::default()));
    let hub = Hub {
        addr,
        phones,
        _dir: dir,
        task,
    };
    let mut phone = join(&hub, &phone_key(), &invite(&hub, "pocket"))
        .await
        .unwrap();
    for (path, body, said) in [
        ("/board/retake", r#"{"ask":"x"}"#, "no answer from a chat"),
        ("/board/dismiss", r#"{"id":"x"}"#, "no sent task x"),
    ] {
        let request = format!(
            "POST {path} HTTP/1.1\r\nHost: hub\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        );
        phone.write(request.as_bytes()).await.unwrap();
        let mut answer = String::new();
        while !answer.contains(said) {
            answer += std::str::from_utf8(&phone.read().await.unwrap()).unwrap();
            assert!(!answer.starts_with("HTTP/1.1 404"), "{path}: {answer}");
        }
        assert!(answer.starts_with("HTTP/1.1 400"), "{path}: {answer}");
    }
}
