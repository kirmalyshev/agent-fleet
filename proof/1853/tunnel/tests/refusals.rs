//! The forwarder serves nothing without the launch secret; the gateway serves no other key.

use af_tunnel::forwarder::{Forwarder, Pairing};
use af_tunnel::{gateway, initiate, keypair};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

struct Rig {
    origin: String,
    launch: String,
    gateway: String,
    hub_public: Vec<u8>,
    phone: Vec<u8>,
    seen: std::sync::Arc<std::sync::Mutex<Vec<String>>>,
}

/// A stand-in hub that records each request's head, a gateway and a forwarder.
async fn rig() -> Rig {
    let hub = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let hub_addr = hub.local_addr().unwrap().to_string();
    let seen: std::sync::Arc<std::sync::Mutex<Vec<String>>> = Default::default();
    let record = seen.clone();
    tokio::spawn(async move {
        loop {
            let (mut c, _) = hub.accept().await.unwrap();
            let record = record.clone();
            tokio::spawn(async move {
                let mut some = [0; 4096];
                let n = c.read(&mut some).await.unwrap();
                record
                    .lock()
                    .unwrap()
                    .push(String::from_utf8_lossy(&some[..n]).into_owned());
                c.write_all(
                    b"HTTP/1.1 200 OK\r\nContent-Length: 5\r\nConnection: close\r\n\r\nboard",
                )
                .await
                .unwrap();
            });
        }
    });
    let (h, p) = (keypair().unwrap(), keypair().unwrap());
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let gw = listener.local_addr().unwrap().to_string();
    tokio::spawn(gateway::run(
        listener,
        gateway::Config {
            private: h.private,
            phones: vec![p.public],
            hub: hub_addr,
            token: "secret-hub-token".into(),
        },
    ));
    let f = Forwarder::bind(Pairing {
        gateway: gw.clone(),
        hub_public: h.public.clone(),
        private: p.private.clone(),
    })
    .unwrap();
    let (origin, launch) = (f.origin(), f.launch_url());
    tokio::spawn(f.run());
    Rig {
        origin,
        launch,
        gateway: gw,
        hub_public: h.public,
        phone: p.private,
        seen,
    }
}

async fn ask(origin: &str, request: &str) -> String {
    let addr = origin.strip_prefix("http://").unwrap();
    let mut c = TcpStream::connect(addr).await.unwrap();
    let request = request.replace("HOST", addr);
    c.write_all(request.as_bytes()).await.unwrap();
    let mut got = Vec::new();
    let _ = tokio::time::timeout(std::time::Duration::from_secs(5), c.read_to_end(&mut got)).await;
    String::from_utf8_lossy(&got).into_owned()
}

#[tokio::test]
async fn nothing_without_the_launch_secret() {
    let rig = rig().await;
    let wrong = "a".repeat(64);
    for request in [
        "GET / HTTP/1.1\r\nHost: HOST\r\n\r\n".to_owned(),
        "GET /board HTTP/1.1\r\nHost: HOST\r\nAuthorization: Bearer phone\r\n\r\n".to_owned(),
        format!("GET / HTTP/1.1\r\nHost: HOST\r\nCookie: af_launch={wrong}\r\n\r\n"),
        format!("GET /__launch?k={wrong} HTTP/1.1\r\nHost: HOST\r\n\r\n"),
        "GET /board/pane HTTP/1.1\r\nHost: HOST\r\nUpgrade: websocket\r\nConnection: Upgrade\r\n\r\n".to_owned(),
    ] {
        let got = ask(&rig.origin, &request).await;
        assert!(got.starts_with("HTTP/1.1 403"), "{request}: {got}");
    }
    assert!(rig.seen.lock().unwrap().is_empty());
}

#[tokio::test]
async fn the_launch_address_sets_the_cookie_and_the_hub_gets_the_token() {
    let rig = rig().await;
    let path = rig.launch.strip_prefix(&rig.origin).unwrap();
    let got = ask(
        &rig.origin,
        &format!("GET {path} HTTP/1.1\r\nHost: HOST\r\n\r\n"),
    )
    .await;
    assert!(got.starts_with("HTTP/1.1 303"), "{got}");
    let cookie = got
        .split("Set-Cookie: ")
        .nth(1)
        .unwrap()
        .split(';')
        .next()
        .unwrap();
    let request = format!(
        "GET /board HTTP/1.1\r\nHost: HOST\r\nCookie: {cookie}\r\nAuthorization: Bearer phone\r\nConnection: close\r\n\r\n"
    );
    let got = ask(&rig.origin, &request).await;
    assert!(got.ends_with("board"), "{got}");
    assert!(!got.contains("secret-hub-token"));
    let seen = rig.seen.lock().unwrap()[0].to_lowercase();
    assert!(
        seen.contains("authorization: bearer secret-hub-token"),
        "{seen}"
    );
    assert!(!seen.contains("af_launch"), "{seen}");

    // With the cookie but another name in Host (DNS rebinding).
    let got = ask(
        &rig.origin,
        &format!("GET /board HTTP/1.1\r\nHost: evil.example\r\nCookie: {cookie}\r\n\r\n"),
    )
    .await;
    assert!(got.starts_with("HTTP/1.1 403"), "{got}");
}

#[tokio::test]
async fn the_gateway_refuses_another_key_and_plain_http() {
    let rig = rig().await;
    // Another phone's key: it is closed with nothing sent through.
    let other = keypair().unwrap();
    let mut wire = TcpStream::connect(&rig.gateway).await.unwrap();
    let _ = initiate(&mut wire, &other.private, &rig.hub_public).await;
    let mut got = Vec::new();
    wire.read_to_end(&mut got).await.ok();
    assert!(got.is_empty());
    // The wrong hub key: the handshake fails.
    let mut wire = TcpStream::connect(&rig.gateway).await.unwrap();
    assert!(
        initiate(&mut wire, &rig.phone, &other.public)
            .await
            .is_err()
    );
    // Plain HTTP gets no answer.
    let mut wire = TcpStream::connect(&rig.gateway).await.unwrap();
    wire.write_all(b"GET / HTTP/1.1\r\nHost: x\r\n\r\n")
        .await
        .unwrap();
    let mut got = Vec::new();
    wire.shutdown().await.ok();
    wire.read_to_end(&mut got).await.ok();
    assert!(got.is_empty(), "{}", String::from_utf8_lossy(&got));
    assert!(rig.seen.lock().unwrap().is_empty());
}
