//! Each refusal, against a stand-in hub that counts who reaches it.

use std::sync::atomic::{AtomicUsize, Ordering};

use snow::Builder;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

use super::*;
use crate::hubs::tests::paired_with;
use crate::noise::{MAX_HANDSHAKE, PATTERN, PROLOGUE, REFUSAL_PAUSE, REFUSALS, receive, send};

/// What the stand-in hub does with a connection.
#[derive(Clone, Copy, PartialEq)]
enum Manner {
    /// Admits, then sends back what it reads.
    Echo,
    /// Closes after message 3, as for a removed phone.
    Refuse,
    /// Closes the first connection after message 3, and admits every later one as `Echo`.
    DropFirst,
    /// Admits as `Echo`, but only after `SLOW`.
    Slow,
    /// Admits, then sends a frame that does not decrypt.
    Garble,
}

const SLOW: Duration = Duration::from_millis(500);

struct Stand {
    paired: Paired,
    dialled: Arc<AtomicUsize>,
    /// The connections on which something came once it was admitted.
    asked: Arc<AtomicUsize>,
    task: JoinHandle<()>,
}

impl Drop for Stand {
    fn drop(&mut self) {
        self.task.abort();
    }
}

async fn stand(manner: Manner) -> Stand {
    let (hub_private, hub_key) = noise::keypair().unwrap();
    let (private, _) = noise::keypair().unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap().to_string();
    let dialled = Arc::new(AtomicUsize::new(0));
    let count = dialled.clone();
    let asked = Arc::new(AtomicUsize::new(0));
    let asking = asked.clone();
    let task = tokio::spawn(async move {
        loop {
            let (mut wire, _) = listener.accept().await.unwrap();
            let before = count.fetch_add(1, Ordering::SeqCst);
            let hub_private = hub_private.clone();
            let asking = asking.clone();
            tokio::spawn(async move {
                let mut noise = Builder::new(PATTERN.parse().unwrap())
                    .prologue(PROLOGUE)
                    .unwrap()
                    .local_private_key(&*hub_private)
                    .unwrap()
                    .build_responder()
                    .unwrap();
                let mut clear = vec![0; 65535];
                let mut out = vec![0; 65535];
                let first = receive(&mut wire, MAX_HANDSHAKE).await.unwrap();
                noise.read_message(&first, &mut clear).unwrap();
                let n = noise.write_message(&[], &mut out).unwrap();
                send(&mut wire, &out[..n]).await.unwrap();
                let third = receive(&mut wire, MAX_HANDSHAKE).await.unwrap();
                noise.read_message(&third, &mut clear).unwrap();
                if manner == Manner::Refuse || (manner == Manner::DropFirst && before == 0) {
                    return;
                }
                if manner == Manner::Slow {
                    tokio::time::sleep(SLOW).await;
                }
                let noise = noise.into_stateless_transport_mode().unwrap();
                let n = noise.write_message(0, &[], &mut out).unwrap();
                send(&mut wire, &out[..n]).await.unwrap();
                if manner == Manner::Garble {
                    send(&mut wire, &[7; 64]).await.unwrap();
                    let _ = wire.read_to_end(&mut Vec::new()).await;
                    return;
                }
                let mut got = 0u64;
                while let Ok(sealed) = receive(&mut wire, 65535).await {
                    let n = noise.read_message(got, &sealed, &mut clear).unwrap();
                    got += 1;
                    if got == 1 {
                        asking.fetch_add(1, Ordering::SeqCst);
                    }
                    let m = noise.write_message(got, &clear[..n], &mut out).unwrap();
                    send(&mut wire, &out[..m]).await.unwrap();
                }
            });
        }
    });
    Stand {
        paired: Paired {
            address,
            hub_key,
            private: *private,
            name: None,
        },
        dialled,
        asked,
        task,
    }
}

async fn forwarder(stand: &Stand) -> Forwarder {
    Forwarder::start(stand.paired.clone(), None).await.unwrap()
}

fn request(f: &Forwarder, path: &str, more: &str) -> String {
    format!(
        "GET {path} HTTP/1.1\r\nHost: 127.0.0.1:{}\r\n{more}\r\n",
        f.port
    )
}

fn cookie(f: &Forwarder) -> String {
    format!("Cookie: af_launch_{}={}\r\n", f.port, f.secret.as_str())
}

/// All the forwarder says to `bytes` before it closes.
async fn says(f: &Forwarder, bytes: &[u8]) -> String {
    let mut wire = TcpStream::connect(("127.0.0.1", f.port)).await.unwrap();
    // It may close with some of them unread.
    let _ = wire.write_all(bytes).await;
    let mut got = Vec::new();
    let read = tokio::time::timeout(Duration::from_secs(8), wire.read_to_end(&mut got));
    let _ = read.await.expect("the forwarder closes");
    String::from_utf8_lossy(&got).into_owned()
}

async fn exactly(wire: &mut TcpStream, n: usize) -> Vec<u8> {
    let mut got = vec![0; n];
    let read = tokio::time::timeout(Duration::from_secs(5), wire.read_exact(&mut got));
    read.await.expect("bytes come back").unwrap();
    got
}

#[tokio::test]
async fn without_the_secret_nothing_is_served_and_the_hub_is_not_dialled() {
    let stand = stand(Manner::Echo).await;
    let f = forwarder(&stand).await;
    let secret = f.secret.as_str();
    let other = "0".repeat(64);
    let right = cookie(&f);
    let port = f.port;
    let refused = [
        request(&f, "/", ""),
        request(&f, "/board", ""),
        request(&f, "/__launch", ""),
        request(&f, &format!("/__launch?k={other}"), ""),
        request(&f, &format!("/__launch?k={}", &secret[1..]), ""),
        request(&f, &format!("/__launch?k={secret}&x=1"), ""),
        format!("POST /__launch?k={secret} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n\r\n"),
        request(&f, "/", &format!("Cookie: af_launch_{port}={other}\r\n")),
        request(&f, "/", &format!("Cookie: af_launch_{port}={secret}0\r\n")),
        // The cookie of another launch's port, and the secret under another name.
        request(&f, "/", &format!("Cookie: af_launch_1={secret}\r\n")),
        request(&f, "/", &format!("Cookie: x={secret}\r\n")),
        // A name that resolves here, a second host, none.
        format!("GET / HTTP/1.1\r\nHost: evil.example:{port}\r\n{right}\r\n"),
        format!("GET / HTTP/1.1\r\nHost: localhost:{port}\r\n{right}\r\n"),
        request(&f, "/", &format!("Host: 127.0.0.1:{port}\r\n{right}")),
        format!("GET / HTTP/1.1\r\n{right}\r\n"),
        // Another page, with the cookie the web view would send along.
        request(&f, "/", &format!("Origin: http://127.0.0.1:1\r\n{right}")),
        request(&f, "/", &format!("Origin: null\r\n{right}")),
        // The secret only in a second request: the first one is what counts.
        format!("{}{}", request(&f, "/", ""), request(&f, "/", &right)),
    ];
    for text in refused {
        let said = says(&f, text.as_bytes()).await;
        assert!(said.starts_with("HTTP/1.1 403 "), "{text:?}: {said}");
        assert!(!said.contains(secret), "{said}");
    }
    assert_eq!(stand.dialled.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn what_is_no_request_gets_not_a_byte() {
    let stand = stand(Manner::Echo).await;
    let f = forwarder(&stand).await;
    let long = request(
        &f,
        "/",
        &format!("X: {}\r\n{}", "a".repeat(MAX_HEAD), cookie(&f)),
    );
    // The last is a head that never ends: its time runs out.
    for bytes in [long.as_bytes(), b"\x16\x03\x01\x00", b"GET / HTTP/1.1\r\n"] {
        assert_eq!(says(&f, bytes).await, "");
    }
    assert_eq!(stand.dialled.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn the_launch_address_sets_a_cookie_no_script_reads() {
    let stand = stand(Manner::Echo).await;
    let f = forwarder(&stand).await;
    let path = format!("/__launch?k={}", f.secret.as_str());
    assert_eq!(f.launch_url(), format!("{}{path}", f.origin()));
    let said = says(&f, request(&f, &path, "").as_bytes()).await;
    assert!(said.starts_with("HTTP/1.1 200 "), "{said}");
    let set = format!(
        "Set-Cookie: af_launch_{}={}; HttpOnly; SameSite=Strict; Path=/\r\n",
        f.port,
        f.secret.as_str()
    );
    assert!(said.contains(&set), "{said}");
    // The page moves on: what it leads to must not learn this address, which holds the secret.
    assert!(said.contains("Referrer-Policy: no-referrer\r\n"), "{said}");
    // A redirect would take the Strict cookie's request for another site's (iOS).
    assert!(!said.contains("Location:"), "{said}");
    assert!(said.ends_with("content=\"0;url=/#token=phone\">"), "{said}");
    assert_eq!(stand.dialled.load(Ordering::SeqCst), 0);
    assert!(!format!("{f:?}").contains(f.secret.as_str()));
}

#[tokio::test]
async fn with_the_cookie_bytes_pass_both_ways_as_they_are() {
    let stand = stand(Manner::Echo).await;
    let f = forwarder(&stand).await;
    let head = request(
        &f,
        "/board",
        &format!("Origin: {}\r\n{}", f.origin(), cookie(&f)),
    );
    let mut wire = TcpStream::connect(("127.0.0.1", f.port)).await.unwrap();
    wire.write_all(head.as_bytes()).await.unwrap();
    assert_eq!(exactly(&mut wire, head.len()).await, head.as_bytes());
    // Longer than one Noise message, and not text.
    let body: Vec<u8> = (0..200_000u32).map(|i| (i % 251) as u8).collect();
    let (mut from, mut to) = wire.split();
    let mut back = vec![0; body.len()];
    let (sent, got) = tokio::join!(to.write_all(&body), from.read_exact(&mut back));
    sent.unwrap();
    got.unwrap();
    assert_eq!(back, body);
    assert_eq!(stand.dialled.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn a_hub_that_refuses_or_is_gone_is_said_without_its_secrets() {
    let refusing = stand(Manner::Refuse).await;
    let f = forwarder(&refusing).await;
    let said = says(&f, request(&f, "/", &cookie(&f)).as_bytes()).await;
    assert!(said.starts_with("HTTP/1.1 401 "), "{said}");
    assert_eq!(refusing.dialled.load(Ordering::SeqCst), REFUSALS);

    let gone = stand(Manner::Echo).await;
    let mut paired = gone.paired.clone();
    drop(gone);
    let free = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    paired.address = free.local_addr().unwrap().to_string();
    drop(free);
    let f = Forwarder::start(paired, None).await.unwrap();
    let said = says(&f, request(&f, "/", &cookie(&f)).as_bytes()).await;
    assert!(said.starts_with("HTTP/1.1 503 "), "{said}");
    assert!(said.ends_with("hub not reachable"), "{said}");
}

/// Only the hub's own refusal is told, and with what was so when the request began.
#[tokio::test]
async fn a_refused_request_is_told_with_what_was_up_when_it_began() {
    let refusing = stand(Manner::Refuse).await;
    let dropping = stand(Manner::DropFirst).await;
    let gone = stand(Manner::Echo).await;
    let mut away = gone.paired.clone();
    drop(gone);
    let free = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    away.address = free.local_addr().unwrap().to_string();
    drop(free);
    let mut other = refusing.paired.clone();
    other.hub_key[0] ^= 1;
    for (paired, told) in [
        (refusing.paired.clone(), vec![1]),
        (dropping.paired.clone(), vec![]),
        (away, vec![]),
        (other, vec![]),
    ] {
        let up = Arc::new(AtomicUsize::new(1));
        let heard = Arc::new(std::sync::Mutex::new(Vec::new()));
        let watch: Watch = Box::new({
            let (up, heard) = (up.clone(), heard.clone());
            move || {
                // A later visit has begun by the time the answer comes.
                let (began, heard) = (up.fetch_add(1, Ordering::SeqCst), heard.clone());
                Box::new(move || heard.lock().unwrap().push(began))
            }
        });
        let f = Forwarder::start(paired, Some(watch)).await.unwrap();
        let mut wire = TcpStream::connect(("127.0.0.1", f.port)).await.unwrap();
        let head = request(&f, "/board", &cookie(&f));
        wire.write_all(head.as_bytes()).await.unwrap();
        // The first byte of an answer, whoever gives it.
        exactly(&mut wire, 1).await;
        assert_eq!(up.load(Ordering::SeqCst), 2);
        assert_eq!(*heard.lock().unwrap(), told);
    }
}

#[tokio::test]
async fn one_handshake_cut_short_is_no_refusal() {
    let stand = stand(Manner::DropFirst).await;
    let f = forwarder(&stand).await;
    let head = request(&f, "/board", &cookie(&f));
    let mut wire = TcpStream::connect(("127.0.0.1", f.port)).await.unwrap();
    wire.write_all(head.as_bytes()).await.unwrap();
    // The hub's echo of the request, and no 401 of the forwarder's.
    let said = exactly(&mut wire, head.len()).await;
    assert_eq!(String::from_utf8_lossy(&said), head);
    assert_eq!(stand.dialled.load(Ordering::SeqCst), 2);
    assert_eq!(stand.asked.load(Ordering::SeqCst), 1);
}

/// The page gives a press up while the hub is dialled, and the person presses again: were the
/// first one carried after all, it would be sent twice.
#[tokio::test]
async fn a_request_given_up_while_the_hub_is_dialled_never_reaches_it() {
    // Given up before the second dial, and while the hub is about to admit the first.
    for manner in [Manner::DropFirst, Manner::Slow] {
        let stand = stand(manner).await;
        let f = forwarder(&stand).await;
        // More than is read with the head: the end comes behind bytes that nobody has read.
        let body = "x".repeat(8 * 1024);
        let press = request(&f, "/board/answer", &cookie(&f)) + &body;
        let mut wire = TcpStream::connect(("127.0.0.1", f.port)).await.unwrap();
        wire.write_all(press.as_bytes()).await.unwrap();
        while stand.dialled.load(Ordering::SeqCst) == 0 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        tokio::time::sleep(SLOW / 5).await;
        drop(wire);
        // Long enough for every dial there could be.
        tokio::time::sleep(REFUSAL_PAUSE * 3 + SLOW).await;
        assert_eq!(stand.dialled.load(Ordering::SeqCst), 1);
        assert_eq!(stand.asked.load(Ordering::SeqCst), 0);
    }
}

#[tokio::test]
async fn a_look_at_a_hub_does_not_believe_one_refusal_either() {
    let each = Duration::from_secs(3);
    for (manner, answer, dialled) in [
        (Manner::DropFirst, Ok(()), 2),
        (Manner::Refuse, Err(Failure::Refused), REFUSALS),
    ] {
        let stand = stand(manner).await;
        let (hubs, id) = paired_with(&stand.paired);
        assert_eq!(hubs.probe_within(&id, each).await, Ok(Some(answer)));
        assert_eq!(stand.dialled.load(Ordering::SeqCst), dialled);
    }
}

#[tokio::test]
async fn a_look_waits_for_a_silent_hub_no_longer_than_it_was_told() {
    let silent = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mut paired = stand(Manner::Echo).await.paired.clone();
    paired.address = silent.local_addr().unwrap().to_string();
    let (hubs, id) = paired_with(&paired);
    let looked = hubs.probe_within(&id, Duration::from_millis(200));
    let looked = tokio::time::timeout(Duration::from_secs(5), looked).await;
    let looked = looked.expect("gives up");
    assert_eq!(looked, Ok(Some(Err(Failure::Unreachable))));
}

#[tokio::test]
async fn another_key_than_the_hubs_is_not_believed() {
    let stand = stand(Manner::Echo).await;
    let mut paired = stand.paired.clone();
    paired.hub_key = noise::keypair().unwrap().1;
    // The stand-in cannot read the first message and hangs up.
    assert_eq!(
        noise::dial(&paired.peer(), &[]).await.err(),
        Some(Failure::NotThisHub)
    );
}

#[tokio::test]
async fn a_frame_that_does_not_decrypt_reaches_nobody() {
    let stand = stand(Manner::Garble).await;
    let f = forwarder(&stand).await;
    let said = says(&f, request(&f, "/", &cookie(&f)).as_bytes()).await;
    assert_eq!(said, "");
}

#[tokio::test]
async fn one_connection_too_many_ends_the_oldest_and_no_other() {
    let stand = stand(Manner::Echo).await;
    let f = forwarder(&stand).await;
    let mut idle = Vec::new();
    for _ in 0..MAX_UNPROVEN {
        idle.push(TcpStream::connect(("127.0.0.1", f.port)).await.unwrap());
    }
    // One more than there is room for, and it is served.
    let said = says(&f, request(&f, "/", "").as_bytes()).await;
    assert!(said.starts_with("HTTP/1.1 403 "), "{said}");
    // Well before the time for a head runs out, which would end it too.
    let mut byte = [0];
    let oldest = tokio::time::timeout(HEAD_TIME / 2, idle[0].read(&mut byte)).await;
    assert!(matches!(oldest, Ok(Ok(0) | Err(_))), "{oldest:?}");
    for recent in [1, MAX_UNPROVEN - 1] {
        let read = idle[recent].read(&mut byte);
        let open = tokio::time::timeout(Duration::from_millis(200), read).await;
        assert!(open.is_err(), "{recent}: {open:?}");
    }
}

#[tokio::test]
async fn a_dropped_forwarder_ends_its_port_and_each_has_its_own_secret() {
    let stand = stand(Manner::Echo).await;
    let one = forwarder(&stand).await;
    let two = forwarder(&stand).await;
    assert_ne!(one.secret.as_str(), two.secret.as_str());
    let mut wire = TcpStream::connect(("127.0.0.1", one.port)).await.unwrap();
    let head = request(&one, "/", &cookie(&one));
    wire.write_all(head.as_bytes()).await.unwrap();
    exactly(&mut wire, head.len()).await;
    let port = one.port;
    drop(one);
    let mut rest = Vec::new();
    let read = tokio::time::timeout(Duration::from_secs(5), wire.read_to_end(&mut rest));
    let _ = read.await.expect("an open connection ends with it");
    assert!(TcpStream::connect(("127.0.0.1", port)).await.is_err());
}

#[tokio::test]
async fn a_forwarder_knows_whether_the_port_is_still_its_own() {
    let stand = stand(Manner::Echo).await;
    let f = forwarder(&stand).await;
    assert!(f.alive().await);
    // Its listener gone, and another in its place on the same port.
    f.task.abort();
    let taken = async {
        loop {
            if let Ok(other) = TcpListener::bind(("127.0.0.1", f.port)).await {
                return other;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    };
    let _other = tokio::time::timeout(Duration::from_secs(5), taken)
        .await
        .expect("the port is free");
    assert!(!f.alive().await);
}
