//! `agent-fleet peek`, run as built: a real hub and a stand-in herdr (#1884).

mod common;

use common::HubSocket;
use std::io::{BufRead as _, BufReader, Write as _};
use std::os::unix::net::UnixListener;
use std::path::Path;
use std::process::{Child, Command, Output};

struct Kill(Child);
impl Drop for Kill {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// herdr's `agent.read`: pane `w:1` shows a screen with control bytes; any other is gone.
fn herdr(sock: &Path) {
    let listener = UnixListener::bind(sock).unwrap();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let mut stream = stream.unwrap();
            let mut line = String::new();
            BufReader::new(&stream).read_line(&mut line).unwrap();
            let req: serde_json::Value = serde_json::from_str(&line).unwrap();
            assert_eq!(req["method"], "agent.read", "peek only reads");
            let id = &req["id"];
            let reply = if req["params"]["target"] == "w:1" {
                serde_json::json!({ "id": id, "result": { "read": {
                    "text": "\u{1b}]0;x\u{7}the screen\u{1b}[2J\nsecond line\u{7}\n\n" } } })
            } else {
                serde_json::json!({ "id": id, "error": {
                    "code": "agent_not_found", "message": "no such agent" } })
            };
            writeln!(stream, "{reply}").unwrap();
        }
    });
}

fn events(db: &Path) -> i64 {
    rusqlite::Connection::open(db)
        .unwrap()
        .query_row("SELECT count(*) FROM events", [], |r| r.get(0))
        .unwrap()
}

#[test]
fn peek_prints_the_screen_and_the_hub_gets_no_event() {
    let home = tempfile::tempdir().unwrap();
    let h = home.path();
    let db = h.join("hub.db");
    let token = h.join("token");
    let sock = h.join("herdr.sock");
    herdr(&sock);
    let command = |args: &[&str]| {
        let mut c = Command::new(env!("CARGO_BIN_EXE_agent-fleet"));
        c.args(args)
            .env("HOME", h)
            .env("XDG_DATA_HOME", h.join("data"))
            .env("XDG_CONFIG_HOME", h.join("config"))
            .env("HERDR_SOCKET_PATH", &sock)
            .env("HERDR_SESSION", "s")
            .env_remove("HERDR_PANE_ID")
            .env_remove("HERDR_ENV")
            .env_remove("AGENT_FLEET_INSTANCE")
            .env_remove("AGENT_FLEET_HOME")
            .env_remove("AGENT_FLEET_CONFIG_DIR");
        c
    };
    let hub = HubSocket::new();
    let addr = hub.addr.clone();
    let _hub = Kill(hub.spawn(&mut command(&[
        "--token-file",
        token.to_str().unwrap(),
        "hub",
        "--listen",
        &addr,
        "--db",
        db.to_str().unwrap(),
    ])));
    let url = format!("http://{addr}");
    let shared = std::fs::read_to_string(&token).unwrap();
    let now = chrono::Utc::now().to_rfc3339();
    let agents = [
        (
            "01J0000000000000000000000A",
            "h",
            "here",
            r#","pane":"w:1""#,
        ),
        (
            "01J0000000000000000000000B",
            "h",
            "gone",
            r#","pane":"w:2""#,
        ),
        (
            "01J0000000000000000000000C",
            "far",
            "away",
            r#","pane":"w:1""#,
        ),
    ];
    for (id, host, name, pane) in agents {
        let event = format!(
            r#"{{"id":"{id}","v":1,"type":"agent.up","ts":"{now}","actor":{{"kind":"host","id":"host:{host}"}},"project":"p","data":{{"agent":"agent:{host}/s/{name}","host":"{host}","state":"idle"{pane}}}}}"#
        );
        let mut c = std::net::TcpStream::connect(&addr).unwrap();
        write!(
            c,
            "POST /events HTTP/1.1\r\nhost: {addr}\r\nauthorization: Bearer {shared}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{event}",
            event.len()
        )
        .unwrap();
        let mut status = String::new();
        BufReader::new(c).read_line(&mut status).unwrap();
        assert!(status.contains("200"), "{status}");
    }
    let before = events(&db);
    let peek = |agent: &str| -> Output {
        command(&[
            "--hub",
            &url,
            "--token-file",
            token.to_str().unwrap(),
            "--host-name",
            "h",
            "peek",
            agent,
        ])
        .output()
        .unwrap()
    };
    let err = |out: &Output| {
        assert!(!out.status.success(), "{out:?}");
        assert!(out.stdout.is_empty(), "{out:?}");
        String::from_utf8_lossy(&out.stderr).into_owned()
    };

    let out = peek("here");
    assert!(out.status.success(), "{out:?}");
    let text = String::from_utf8(out.stdout).unwrap();
    assert!(text.ends_with("the screen\nsecond line\n"), "{text:?}");
    assert!(
        !text.chars().any(|c| c.is_control() && c != '\n'),
        "{text:?}"
    );

    let gone = err(&peek("gone"));
    assert!(
        gone.contains("pane w:2") && gone.contains("is gone"),
        "{gone}"
    );
    let away = err(&peek("away"));
    assert!(away.contains("runs on far"), "{away}");
    let nobody = err(&peek("agent:h/s/nobody"));
    assert!(nobody.contains("is up"), "{nobody}");

    assert_eq!(events(&db), before, "peek wrote an event");
}
