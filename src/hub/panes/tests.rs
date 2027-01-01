//! The pane view against a fake `herdr` binary and a fake herdr socket.

use super::*;
use crate::event::{Actor, ActorKind, AgentRole, AgentState, AgentUp, Envelope, Known};
use crate::hub::{Hub, Scope, Tokens};
use crate::store::Store;
use std::path::Path;
use std::sync::Mutex;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixListener;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::{Error as WsError, Message as Ws};

const COORD: &str = "agent:h/s/coord";
const LEAD: &str = "agent:h/s/pay";
const WORKER: &str = "agent:h/s/worker";
const FAR: &str = "agent:elsewhere/s/far";

/// What the fake herdr says and was asked.
#[derive(Default)]
struct Mux {
    /// The pane's shell pid, which the test's `size` reads back as the column count.
    cols: u64,
    /// How long the pane's size takes to read: a slow machine's start.
    slow: Duration,
    /// How long the check of the pane's occupant takes: a slow pane call.
    stuck: Duration,
    /// The agent in the pane: none, or one herdr may name.
    agent: Option<Option<String>>,
    /// A permission prompt comes up as the next paste lands.
    prompts: Option<Shared>,
    calls: Vec<(String, Value)>,
    /// How far the pane is scrolled back, and whether `pane.scroll` is refused.
    scrolled: (u64, bool),
    /// The rows herdr keeps above the screen; `None` says none of it, as an older herdr.
    above: Option<u64>,
    /// How many calls of a method are acted on and get no answer.
    lost: BTreeMap<&'static str, u32>,
    /// This call is acted on, and herdr hangs from there for as long as it is named here.
    hangs: Option<&'static str>,
    /// How long the answer to a call of a method is on its way: what it says is from before.
    late: BTreeMap<&'static str, Duration>,
    /// The pane is gone.
    closed: bool,
    /// herdr's id of the pane's terminal.
    terminal: &'static str,
    /// What the pane shows, and what herdr says of its agent.
    screen: String,
    status: &'static str,
}

struct Rig {
    dir: tempfile::TempDir,
    mux: Arc<Mutex<Mux>>,
    hub: Shared,
    addr: std::net::SocketAddr,
}

fn post(hub: &Shared, actor: &str, kind: ActorKind, body: Known) {
    let actor = Actor {
        kind,
        id: actor.into(),
    };
    let raw = serde_json::to_value(Envelope::new(actor, "p", body)).unwrap();
    let scope = Scope::Shared(Arc::default());
    hub.lock().unwrap().submit_as(&raw, &scope).unwrap();
}

fn up(hub: &Shared, agent: &str, host: &str, pane: &str) {
    let body = Known::AgentUp(AgentUp {
        agent: agent.into(),
        host: host.into(),
        kind: Some("claude".into()),
        state: AgentState::Idle,
        pane: Some(pane.into()),
    });
    post(hub, &format!("host:{host}"), ActorKind::Host, body);
}

fn role(hub: &Shared, agent: &str, level: Level, domain: Option<&str>) {
    let body = Known::AgentRole(AgentRole {
        agent: agent.into(),
        level: Some(level),
        lead: None,
        domain: domain.map(Into::into),
    });
    post(hub, agent, ActorKind::Agent, body);
}

/// herdr's socket: one request a connection.
fn serve_mux(sock: &Path, mux: Arc<Mutex<Mux>>) {
    let listener = UnixListener::bind(sock).unwrap();
    tokio::spawn(async move {
        while let Ok((conn, _)) = listener.accept().await {
            // Side by side, as herdr does: a call that hangs holds no other.
            tokio::spawn(answer(conn, mux.clone()));
        }
    });
}

async fn answer(conn: tokio::net::UnixStream, mux: Arc<Mutex<Mux>>) {
    let (rd, mut wr) = conn.into_split();
    let Ok(Some(line)) = BufReader::new(rd).lines().next_line().await else {
        return;
    };
    let req: Value = serde_json::from_str(&line).unwrap();
    let method = req["method"].as_str().unwrap().to_string();
    if method == "pane.process_info" || method == "agent.get" {
        let wait = {
            let mux = mux.lock().unwrap();
            match method.as_str() {
                "agent.get" => mux.stuck,
                _ => mux.slow,
            }
        };
        tokio::time::sleep(wait).await;
    }
    let reply = {
        let mut mux = mux.lock().unwrap();
        match method.as_str() {
            // Asked with every check, so it is not among the writes a test counts.
            "pane.get" => {
                json!({ "result": { "pane": { "terminal_id": mux.terminal, "scroll": { "offset_from_bottom": mux.scrolled.0, "max_offset_from_bottom": mux.above } } } })
            }
            // The look before a held key; a history is read with another source.
            "pane.read" if req["params"]["source"] == "visible" => {
                json!({ "result": { "read": { "text": mux.screen } } })
            }
            "pane.scroll" if mux.scrolled.1 => {
                json!({ "error": { "code": "unknown_method" } })
            }
            "pane.process_info" if mux.closed => {
                json!({ "error": { "code": "pane_not_found" } })
            }
            "pane.process_info" => {
                json!({ "result": { "process_info": { "shell_pid": mux.cols } } })
            }
            "agent.get" => match &mux.agent {
                Some(name) => {
                    json!({ "result": { "agent": { "agent": "claude", "name": name, "terminal_id": mux.terminal, "agent_status": mux.status } } })
                }
                None => json!({ "error": { "code": "agent_not_found" } }),
            },
            _ => {
                if method == "pane.send_input"
                    && let Some(hub) = mux.prompts.take()
                {
                    blocked(&hub);
                }
                mux.calls.push((method.clone(), req["params"].clone()));
                if method == "pane.scroll" {
                    mux.scrolled.0 = 0;
                }
                json!({ "result": { "read": { "text": "older\nlines" } } })
            }
        }
    };
    while mux.lock().unwrap().hangs == Some(method.as_str()) {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    let late = mux.lock().unwrap().late.get(method.as_str()).copied();
    tokio::time::sleep(late.unwrap_or_default()).await;
    let is_lost = match mux.lock().unwrap().lost.get_mut(method.as_str()) {
        Some(left @ 1..) => {
            *left -= 1;
            true
        }
        _ => false,
    };
    if !is_lost {
        let _ = wr.write_all(format!("{reply}\n").as_bytes()).await;
    }
}

/// Removes a rig's folder, which a stand-in may still be starting in: under another name no
/// script finds it, as each writes by the whole old path (#2306).
fn remove_rig_folder(dir: &Path) {
    let mut gone = dir.as_os_str().to_owned();
    gone.push(".gone");
    let gone = std::path::PathBuf::from(gone);
    // lint-allow(proof): only the temp folder the rig made, renamed just before, in a test
    let removed = std::fs::rename(dir, &gone).and_then(|()| std::fs::remove_dir_all(&gone));
    if let Err(e) = removed
        && !std::thread::panicking()
    {
        let left: Vec<_> = [dir, &gone]
            .into_iter()
            .flat_map(|d| std::fs::read_dir(d).into_iter().flatten().flatten())
            .map(|f| f.path())
            .collect();
        panic!("cannot remove {}: {e}; left: {left:?}", dir.display());
    }
}

/// `TempDir` says nothing when it cannot remove its folder.
impl Drop for Rig {
    fn drop(&mut self) {
        remove_rig_folder(self.dir.path());
    }
}

/// A script that outlives its test makes `args` anew while the folder is removed. The files
/// make the removal long enough for that to happen.
#[test]
fn a_rigs_folder_goes_while_a_script_still_writes_in_it() {
    let dir = tempfile::tempdir().unwrap();
    for i in 0..5000 {
        std::fs::write(dir.path().join(i.to_string()), "").unwrap();
    }
    let writer = std::process::Command::new("sh")
        .args([
            "-c",
            r#"while :; do echo x >>"$1/args"; done 2>/dev/null"#,
            "sh",
        ])
        .arg(dir.path())
        .spawn()
        .unwrap();
    let watch = crate::test_watch::Watch::new();
    watch.keep(writer);
    let args = dir.path().join("args");
    while !args.exists() {
        std::thread::sleep(Duration::from_millis(5));
    }
    remove_rig_folder(dir.path());
    assert!(!dir.path().exists());
}

async fn rig() -> Rig {
    rig_pinging(Duration::from_secs(600)).await
}

async fn rig_pinging(ping: Duration) -> Rig {
    let dir = tempfile::tempdir().unwrap();
    let at = dir.path().display().to_string();
    let sock = dir.path().join("h.sock");
    let herdr = dir.path().join("herdr");
    crate::write_script(
        &herdr,
        &format!(
            r#"#!/bin/sh
case "$*" in
*"session control"*)
  echo $$ >>{at}/controls
  echo "$*" >>{at}/args
  if [ -f {at}/busy ]; then echo '{{"type":"terminal.closed","reason":"already has an attached client"}}'
  else cat >/dev/null; fi ;;
*"session list"*)
  echo '{{"sessions":[{{"name":"s","running":true,"socket_path":"{at}/h.sock"}}]}}' ;;
*observe*)
  echo $$ >>{at}/pids
  echo "$*" >>{at}/args
  [ -f {at}/slow ] && sleep 1
  echo '{{"type":"terminal.frame","seq":1,"full":true,"width":80,"height":24,"bytes":"aGk="}}'
  while [ ! -f {at}/close ]; do sleep 0.05; done
  echo '{{"type":"terminal.closed","reason":"terminal exited"}}' ;;
esac
"#
        ),
    );
    let mux = Arc::new(Mutex::new(Mux {
        above: None,
        late: BTreeMap::new(),
        cols: 80,
        slow: Duration::ZERO,
        stuck: Duration::ZERO,
        agent: Some(None),
        prompts: None,
        calls: Vec::new(),
        scrolled: (0, false),
        lost: BTreeMap::new(),
        hangs: None,
        closed: false,
        terminal: "t1",
        screen: String::new(),
        status: "working",
    }));
    serve_mux(&sock, mux.clone());
    let mut hub = Hub::new(Store::memory().unwrap()).unwrap();
    hub.local = Local {
        host: "h".into(),
        data: Some(dir.path().join("data")),
        herdr: herdr.display().to_string(),
        orca: dir.path().join("orca").display().to_string(),
        size: |cols| Some((u16::try_from(cols).ok()?, 24)),
        ping,
    };
    let table = dir.path().join("tokens");
    std::fs::write(&table, "host:h scoped\n").unwrap();
    let tokens = Tokens::load("shared".into(), &table).unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let hub = Arc::new(Mutex::new(hub));
    let app = crate::hub::router_shared(hub.clone(), tokens);
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    for (agent, host, pane) in [
        (COORD, "h", "w1:p1"),
        (LEAD, "h", "w1:p2"),
        (WORKER, "h", "w1:p3"),
        (FAR, "elsewhere", "w1:p1"),
    ] {
        up(&hub, agent, host, pane);
    }
    role(&hub, COORD, Level::RootCoordinator, None);
    role(&hub, LEAD, Level::DomainLead, Some("payments"));
    role(&hub, FAR, Level::DomainLead, Some("search"));
    role(&hub, WORKER, Level::Implementer, None);
    Rig {
        dir,
        mux,
        hub,
        addr,
    }
}

type Socket =
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

impl Rig {
    fn hex(token: &str) -> String {
        token.bytes().map(|b| format!("{b:02x}")).collect()
    }

    /// `origin`: `None` is the hub's own. The status of a refused upgrade, or the socket.
    async fn open(
        &self,
        agent: &str,
        token: Option<&str>,
        origin: Option<&str>,
    ) -> Result<Socket, u16> {
        let url = format!("ws://{}/board/pane?agent={agent}", self.addr);
        let mut req = url.into_client_request().unwrap();
        let own = format!("http://{}", self.addr);
        let origin = origin.unwrap_or(&own);
        if !origin.is_empty() {
            req.headers_mut().insert("origin", origin.parse().unwrap());
        }
        let mut offered = PROTOCOL.to_string();
        if let Some(t) = token {
            offered = format!("{offered}, token.{}", Self::hex(t));
        }
        req.headers_mut()
            .insert("sec-websocket-protocol", offered.parse().unwrap());
        match tokio_tungstenite::connect_async(req).await {
            Ok((socket, reply)) => {
                assert_eq!(reply.headers()["sec-websocket-protocol"], PROTOCOL);
                Ok(socket)
            }
            Err(WsError::Http(r)) => Err(r.status().as_u16()),
            Err(e) => panic!("{e}"),
        }
    }

    async fn pane(&self, agent: &str) -> Socket {
        let mut socket = self.open(agent, Some("shared"), None).await.unwrap();
        hello(&mut socket).await;
        assert_eq!(next(&mut socket).await["type"], "terminal.frame");
        socket
    }

    fn read(&self, file: &str) -> String {
        std::fs::read_to_string(self.dir.path().join(file)).unwrap_or_default()
    }

    fn calls(&self) -> Vec<(String, Value)> {
        self.mux.lock().unwrap().calls.clone()
    }
}

/// What a hub says first on every socket.
async fn hello(socket: &mut Socket) {
    assert_eq!(next(socket).await, json!({"type": "answers"}));
    assert_eq!(next(socket).await, json!({"type": "composes"}));
    assert_eq!(next(socket).await, json!({"type": "remembers"}));
    // Every agent of the rig is Claude, which takes Ctrl+J for a new line (#2093).
    assert_eq!(next(socket).await, json!({"type": "newline", "text": "\n"}));
}

/// The next message but the hub's own beats, which come each second; `Null` once the hub
/// closed the socket. A stand-in host's beat, whose clock reads next to nothing, is a message.
async fn next(socket: &mut Socket) -> Value {
    loop {
        let v = raw(socket).await;
        if v["type"] != "beat" || v["at"].as_u64().is_some_and(|at| at < 1_000_000) {
            return v;
        }
    }
}

async fn raw(socket: &mut Socket) -> Value {
    loop {
        let wait = tokio::time::timeout(Duration::from_secs(20), socket.next());
        match wait.await.expect("the hub said nothing") {
            Some(Ok(Ws::Text(t))) => return serde_json::from_str(&t).unwrap(),
            Some(Ok(Ws::Ping(_) | Ws::Pong(_))) => {}
            _ => return Value::Null,
        }
    }
}

async fn say(socket: &mut Socket, input: Value) {
    socket
        .send(Ws::Text(input.to_string().into()))
        .await
        .unwrap();
}

async fn until(what: &str, done: impl Fn() -> bool) {
    for _ in 0..1000 {
        if done() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("never: {what}");
}

fn alive(pid: &str) -> bool {
    std::process::Command::new("ps")
        .args(["-p", pid])
        .stdout(Stdio::null())
        .status()
        .unwrap()
        .success()
}

#[tokio::test]
async fn only_the_boards_own_page_with_the_shared_token_opens_a_lead() {
    let rig = rig().await;
    let status = async |agent, token, origin| rig.open(agent, token, origin).await.err();
    let shared = Some("shared");
    assert_eq!(status(COORD, shared, Some("")).await, Some(403));
    let foreign = Some("http://evil.example");
    assert_eq!(status(COORD, shared, foreign).await, Some(403));
    assert_eq!(status(COORD, None, None).await, Some(401));
    assert_eq!(status(COORD, Some("wrong"), None).await, Some(401));
    assert_eq!(status(COORD, Some("scoped"), None).await, Some(403));
    assert_eq!(status(WORKER, shared, None).await, Some(403));
    assert_eq!(status("agent:h/s/nobody", shared, None).await, Some(403));
    // Another machine's seat is upgraded, and told why in messages: its host offers nothing.
    let mut far = rig.open(FAR, shared, None).await.unwrap();
    assert_eq!(next(&mut far).await["type"], "machine");
    assert_eq!(next(&mut far).await["type"], "answers");
    let end = next(&mut far).await;
    assert_eq!(
        (&end["type"], &end["final"]),
        (&json!("gone"), &json!(true))
    );
    assert!(rig.open(LEAD, shared, None).await.is_ok());

    let list = format!("http://{}/board/panes", rig.addr);
    let client = reqwest::Client::new();
    let get = |token: &str| client.get(&list).bearer_auth(token).send();
    assert_eq!(get("scoped").await.unwrap().status(), 403);
    assert_eq!(get("wrong").await.unwrap().status(), 401);
    let body: Value = get("shared").await.unwrap().json().await.unwrap();
    let panes = body["panes"].as_array().unwrap();
    let shown: Vec<&str> = panes.iter().map(|p| p["agent"].as_str().unwrap()).collect();
    assert_eq!(shown, [COORD, FAR, LEAD], "the coordinator, then the leads");
    assert!(panes[0]["reason"].is_null());
    let why = panes[1]["reason"].as_str().unwrap();
    assert_eq!(why, "it runs on host elsewhere, another computer");
    let command = format!("agent-fleet peek {FAR}");
    // Its host offers nothing: what shows the screen there, then what turns reading on.
    let says = "Shows its screen there, once";
    let first = serde_json::json!({ "says": says, "machine": "elsewhere", "command": command });
    assert_eq!(panes[1]["commands"][0], first);
    assert_eq!(panes[1]["commands"].as_array().unwrap().len(), 3);
    assert!(panes[0].get("commands").is_none());
    assert!(panes[0].get("pane").is_none(), "no pane id leaves the hub");
}

#[tokio::test]
async fn a_paired_phone_has_the_board_and_its_panes_until_it_is_removed() {
    let rig = rig().await;
    let dir = tempfile::tempdir().unwrap();
    let (peer, phones) = crate::hub::phones::test_peer(dir.path());
    let app = crate::hub::phones::phone_router(rig.hub.clone(), Scope::Shared(Default::default()))
        .layer(axum::Extension(axum::extract::ConnectInfo(peer)));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

    let client = reqwest::Client::new();
    let status = async |path: &str| {
        let url = format!("http://{addr}{path}");
        client.get(url).send().await.unwrap().status().as_u16()
    };
    // No token is sent with any of these.
    for path in [
        "/",
        "/board",
        "/board/panes",
        "/stats",
        "/flow",
        "/disk",
        "/did",
        "/kept",
        "/tokens",
    ] {
        assert_eq!(status(path).await, 200, "{path}");
    }
    for path in [
        "/state",
        "/events",
        "/events/stream",
        "/schema",
        "/phones/devices",
    ] {
        assert_eq!(status(path).await, 404, "{path}");
    }
    for path in ["/events", "/phones/pair", "/phones/remove"] {
        let url = format!("http://{addr}{path}");
        let sent = client.post(url).send().await.unwrap();
        assert_eq!(sent.status(), 404, "{path}");
    }

    let url = format!("ws://{addr}/board/pane?agent={LEAD}");
    // Only the page this port served: not another site's, and not a program that names none.
    for origin in [Some("http://evil.example"), None] {
        let mut req = url.clone().into_client_request().unwrap();
        if let Some(o) = origin {
            req.headers_mut().insert("origin", o.parse().unwrap());
        }
        req.headers_mut()
            .insert("sec-websocket-protocol", PROTOCOL.parse().unwrap());
        match tokio_tungstenite::connect_async(req).await {
            Err(WsError::Http(r)) => assert_eq!(r.status(), 403, "{origin:?}"),
            other => panic!("{origin:?}: {other:?}"),
        }
    }
    let mut req = url.into_client_request().unwrap();
    let own = format!("http://{addr}");
    req.headers_mut().insert("origin", own.parse().unwrap());
    req.headers_mut()
        .insert("sec-websocket-protocol", PROTOCOL.parse().unwrap());
    let (mut socket, _) = tokio_tungstenite::connect_async(req).await.unwrap();
    hello(&mut socket).await;
    assert_eq!(next(&mut socket).await["type"], "terminal.frame");
    say(&mut socket, json!({"type": "text", "text": "ls"})).await;
    until("the phone's text is typed", || rig.calls().len() == 1).await;

    assert!(phones.remove("pocket").unwrap());
    say(&mut socket, json!({"type": "text", "text": "rm"})).await;
    let answer = said(&mut socket).await;
    assert_eq!(answer["reason"], "this device was removed", "{answer}");
    assert_eq!(rig.calls().len(), 1);
    assert_eq!(status("/board").await, 401);
}

#[tokio::test]
async fn input_reaches_the_agents_pane_in_the_order_typed_and_is_not_logged() {
    let rig = rig().await;
    let mut socket = rig.pane(LEAD).await;
    let logged = rig.hub.lock().unwrap().store.len().unwrap();
    for i in 0..20 {
        say(&mut socket, json!({"type": "text", "text": i.to_string()})).await;
    }
    for text in ["\r", "\u{3}", "after"] {
        say(&mut socket, json!({"type": "text", "text": text})).await;
    }
    say(&mut socket, json!({"type": "paste", "text": "a\rb"})).await;
    say(&mut socket, json!({"type": "key", "key": "up"})).await;
    // Neither a pane id nor a command can be named.
    say(&mut socket, json!({"type": "key", "key": "ctrl+c"})).await;
    say(&mut socket, json!({"type": "run", "text": "rm"})).await;
    say(&mut socket, json!({"type": "history"})).await;
    assert_eq!(
        said(&mut socket).await,
        json!({"type": "history", "text": "older\nlines"})
    );
    let calls = rig.calls();
    let written: Vec<&str> = calls
        .iter()
        .filter(|c| c.0 == "pane.send_text")
        .map(|c| {
            assert_eq!(c.1["pane_id"], "w1:p2");
            c.1["text"].as_str().unwrap()
        })
        .collect();
    // Printable runs may arrive joined; a control key never is.
    let typed: String = (0..20).map(|i| i.to_string()).collect();
    assert_eq!(written.concat(), format!("{typed}\r\u{3}after"));
    assert_eq!(written[written.len() - 3..], ["\r", "\u{3}", "after"]);
    let rest: Vec<&str> = calls[written.len()..]
        .iter()
        .map(|c| c.0.as_str())
        .collect();
    assert_eq!(rest, ["pane.send_input", "pane.send_keys", "pane.read"]);
    assert_eq!(calls[written.len() + 1].1["keys"], json!(["up"]));
    assert_eq!(rig.hub.lock().unwrap().store.len().unwrap(), logged);
    assert!(
        rig.read("args")
            .contains("--session s terminal session observe w1:p2")
    );
    assert!(!rig.read("args").contains("control"));
}

#[tokio::test]
async fn the_observer_ends_when_the_socket_closes() {
    let rig = rig().await;
    let mut socket = rig.pane(COORD).await;
    let pid = rig.read("pids").trim().to_string();
    assert!(alive(&pid));
    socket.close(None).await.unwrap();
    until("the observer ended", || !alive(&pid)).await;
}

#[tokio::test]
async fn a_closed_pane_is_reported() {
    let rig = rig().await;
    let mut socket = rig.pane(COORD).await;
    std::fs::write(rig.dir.path().join("close"), "").unwrap();
    assert_eq!(
        next(&mut socket).await,
        json!({"type": "gone", "reason": "terminal exited"})
    );
    assert_eq!(next(&mut socket).await, Value::Null);
}

#[tokio::test]
async fn nothing_is_typed_at_a_shell_or_at_another_agent() {
    let rig = rig().await;
    let mut socket = rig.pane(LEAD).await;
    for agent in [None, Some(Some("someone-else".to_string()))] {
        rig.mux.lock().unwrap().agent = agent;
        say(&mut socket, json!({"type": "text", "text": "x"})).await;
        assert_eq!(said(&mut socket).await["type"], "refused");
    }
    assert!(rig.calls().is_empty());
    rig.mux.lock().unwrap().agent = Some(Some("pay".into()));
    say(&mut socket, json!({"type": "text", "text": "x"})).await;
    until("its own agent is typed at", || rig.calls().len() == 1).await;
}

#[tokio::test]
async fn a_replaced_agent_is_reported_and_its_observer_ends() {
    let rig = rig().await;
    let mut socket = rig.pane(LEAD).await;
    let pid = rig.read("pids").trim().to_string();
    up(&rig.hub, LEAD, "h", "w1:p9");
    assert_eq!(
        next(&mut socket).await,
        json!({"type": "gone", "reason": "the agent was replaced"})
    );
    until("the observer ended", || !alive(&pid)).await;
}

#[tokio::test]
async fn the_view_follows_the_panes_size() {
    let rig = rig().await;
    let mut socket = rig.pane(COORD).await;
    rig.mux.lock().unwrap().cols = 132;
    assert_eq!(next(&mut socket).await["type"], "terminal.frame");
    let args = rig.read("args");
    let sizes: Vec<&str> = args
        .lines()
        .map(|l| &l[l.find("--cols").unwrap()..])
        .collect();
    assert_eq!(sizes, ["--cols 80 --rows 24", "--cols 132 --rows 24"]);
    let first = rig.read("pids").lines().next().unwrap().to_string();
    until("the old observer ended", || !alive(&first)).await;
}

#[tokio::test]
async fn nothing_the_hub_starts_for_a_socket_stays_its_child() {
    let rig = rig().await;
    let mut socket = rig.pane(COORD).await;
    let observer = rig.read("pids").trim().to_string();
    let parent = ppid(&observer);
    // Neither it nor its shell: after an exec there is nothing left for the hub to reap.
    let me = std::process::id().to_string();
    assert_ne!(parent, me);
    assert_ne!(ppid(&parent), me);
    socket.close(None).await.unwrap();
    until("the observer and its shell ended", || {
        !alive(&observer) && !alive(&parent)
    })
    .await;
}

#[tokio::test]
async fn the_pane_is_resized_only_on_a_press_and_until_released() {
    let rig = rig().await;
    let mut socket = rig.pane(COORD).await;
    assert!(rig.read("controls").is_empty(), "opening resizes nothing");
    let on = json!({"type": "fit", "on": true});
    let off = json!({"type": "fit", "on": false});
    say(
        &mut socket,
        json!({"type": "fit", "cols": 90, "rows": 9000}),
    )
    .await;
    assert_eq!(next(&mut socket).await, on);
    // The fake writes `args` after `controls`.
    until("control runs", || {
        rig.read("args")
            .contains("control w1:p1 --cols 90 --rows 200")
    })
    .await;
    assert!(!rig.read("args").contains("takeover"));
    let first = rig.read("controls").trim().to_string();
    say(&mut socket, json!({"type": "release"})).await;
    assert_eq!(next(&mut socket).await, off);
    until("released", || !alive(&first)).await;
    // A closed socket releases it too.
    say(&mut socket, json!({"type": "fit", "cols": 90, "rows": 30})).await;
    assert_eq!(next(&mut socket).await, on);
    until("control runs", || rig.read("controls").lines().count() == 2).await;
    let second = rig.read("controls").lines().nth(1).unwrap().to_string();
    socket.close(None).await.unwrap();
    until("released by the close", || !alive(&second)).await;
}

#[tokio::test]
async fn a_size_herdr_will_not_give_is_said() {
    let rig = rig().await;
    std::fs::write(rig.dir.path().join("busy"), "").unwrap();
    let mut socket = rig.pane(COORD).await;
    say(&mut socket, json!({"type": "fit", "cols": 90, "rows": 30})).await;
    assert_eq!(next(&mut socket).await["on"], true);
    assert_eq!(next(&mut socket).await["on"], false);
    assert_eq!(
        next(&mut socket).await["reason"],
        "already has an attached client"
    );
}

#[tokio::test]
async fn a_browser_that_answers_no_ping_is_let_go() {
    let rig = rig_pinging(Duration::from_millis(100)).await;
    // Never read again, so no pong goes back, and no close either.
    let _socket = rig.pane(COORD).await;
    let observer = rig.read("pids").trim().to_string();
    until("the observer ended", || !alive(&observer)).await;
}

/// #1564: the hub let a browser go for two silent ping intervals before it had pinged it once,
/// when the pane took that long to start.
#[tokio::test]
async fn a_pane_slow_to_start_is_not_let_go_before_it_was_pinged() {
    let rig = rig_pinging(Duration::from_millis(100)).await;
    // The size is read before the first ping, the first frame comes after it.
    rig.mux.lock().unwrap().slow = Duration::from_millis(500);
    std::fs::write(rig.dir.path().join("slow"), "").unwrap();
    rig.pane(COORD).await;
}

fn ppid(pid: &str) -> String {
    let out = std::process::Command::new("ps")
        .args(["-o", "ppid=", "-p", pid])
        .output()
        .unwrap();
    String::from_utf8(out.stdout).unwrap().trim().to_string()
}

/// #1855: what the page asks to know whether the socket still carries, and what may be lost.
#[tokio::test]
async fn numbered_input_is_confirmed_once_written_and_a_refused_one_is_named() {
    let rig = rig().await;
    let mut socket = rig.pane(LEAD).await;
    say(&mut socket, json!({"type": "text", "text": "a", "n": 1})).await;
    assert_eq!(said(&mut socket).await, json!({"type": "typed", "n": 1}));
    assert_eq!(rig.calls().len(), 1, "written, then confirmed");
    say(&mut socket, json!({"type": "key", "key": "up", "n": 2})).await;
    assert_eq!(said(&mut socket).await, json!({"type": "typed", "n": 2}));
    // A shell now: the refusal names it, and nothing confirms it.
    rig.mux.lock().unwrap().agent = None;
    say(&mut socket, json!({"type": "paste", "text": "b", "n": 3})).await;
    let got = said(&mut socket).await;
    assert_eq!(
        (got["type"].as_str(), got["n"].as_u64()),
        (Some("refused"), Some(3))
    );
    say(&mut socket, json!({"type": "probe", "n": 4})).await;
    assert_eq!(said(&mut socket).await, json!({"type": "probed", "n": 4}));
}

/// The page's three signs of a return can fire at once, and it waits for the last one's answer.
#[tokio::test]
async fn of_probes_sent_at_once_the_newest_is_answered() {
    let rig = rig().await;
    let mut socket = rig.pane(LEAD).await;
    for n in 1..=3 {
        let probe = json!({"type": "probe", "n": n}).to_string();
        socket.feed(Ws::Text(probe.into())).await.unwrap();
    }
    socket.flush().await.unwrap();
    while next(&mut socket).await != json!({"type": "probed", "n": 3}) {}
}

/// An older page numbers nothing and is told of nothing new after the hello it ignores.
#[tokio::test]
async fn unnumbered_input_is_not_confirmed() {
    let rig = rig().await;
    let mut socket = rig.pane(LEAD).await;
    say(&mut socket, json!({"type": "text", "text": "a"})).await;
    say(&mut socket, json!({"type": "history"})).await;
    assert_eq!(said(&mut socket).await["type"], "history");
}

#[tokio::test]
async fn a_probe_does_not_wait_for_a_slow_pane_call() {
    let rig = rig().await;
    let mut socket = rig.pane(LEAD).await;
    // Within the second a write has.
    rig.mux.lock().unwrap().stuck = Duration::from_millis(700);
    say(&mut socket, json!({"type": "text", "text": "a", "n": 1})).await;
    say(&mut socket, json!({"type": "probe", "n": 2})).await;
    assert_eq!(said(&mut socket).await, json!({"type": "probed", "n": 2}));
    assert!(rig.calls().is_empty(), "the pane call is still running");
    assert_eq!(said(&mut socket).await, json!({"type": "typed", "n": 1}));
}

/// #1465: the composer's message is one paste and then Enter.
#[tokio::test]
async fn a_composed_message_is_pasted_once_and_entered() {
    let rig = rig().await;
    let files = rig.dir.path().join("files");
    let file = crate::files::new_name("png");
    crate::files::write_private(&files, &file, b"x").unwrap();
    rig.hub.lock().unwrap().files = Some(files.clone());
    let mut socket = rig.pane(LEAD).await;
    let send = json!({"type": "send", "text": "one\r\ntwo\u{1b}[201~\n", "files": [file], "n": 1});
    say(&mut socket, send).await;
    assert_eq!(said(&mut socket).await, json!({"type": "typed", "n": 1}));
    let calls = rig.calls();
    assert_eq!(calls.len(), 2, "{calls:?}");
    let path = crate::files::dropped(&files.join(&file));
    assert_eq!(calls[0].0, "pane.send_input");
    assert_eq!(calls[0].1["text"], format!("one\rtwo[201~\r{path} "));
    assert_eq!(calls[1].0, "pane.send_text");
    assert_eq!(calls[1].1["text"], "\r");
}

#[tokio::test]
async fn a_refused_paste_is_not_followed_by_enter() {
    let rig = rig().await;
    let mut socket = rig.pane(LEAD).await;
    for bad in [
        json!({"type": "send", "text": "x", "files": ["01ARZ3NDEKTSV4RRFFQ69G5FAV.png"], "n": 1}),
        json!({"type": "send", "text": " \n", "n": 2}),
    ] {
        let n = bad["n"].clone();
        say(&mut socket, bad).await;
        let got = said(&mut socket).await;
        assert_eq!((got["type"].as_str(), &got["n"]), (Some("refused"), &n));
    }
    rig.mux.lock().unwrap().agent = None;
    say(&mut socket, json!({"type": "send", "text": "x", "n": 3})).await;
    assert_eq!(said(&mut socket).await["type"], "refused");
    assert!(rig.calls().is_empty(), "{:?}", rig.calls());
}

/// The page may not know yet that the pane waits at a prompt.
#[tokio::test]
async fn a_blocked_pane_takes_a_message_only_when_the_person_says_so() {
    let rig = rig().await;
    let mut socket = rig.pane(LEAD).await;
    blocked(&rig.hub);
    say(&mut socket, json!({"type": "send", "text": "x", "n": 1})).await;
    let got = said(&mut socket).await;
    assert_eq!(
        (got["blocked"].as_bool(), got["n"].as_u64()),
        (Some(true), Some(1))
    );
    assert!(rig.calls().is_empty());
    // Its menu's keys pass.
    say(&mut socket, json!({"type": "text", "text": "1", "n": 2})).await;
    assert_eq!(said(&mut socket).await, json!({"type": "typed", "n": 2}));
    say(
        &mut socket,
        json!({"type": "send", "text": "x", "anyway": true, "n": 3}),
    )
    .await;
    assert_eq!(said(&mut socket).await, json!({"type": "typed", "n": 3}));
    assert_eq!(rig.calls().len(), 3);
}

/// The lead's pane now waits at a prompt.
fn blocked(hub: &Shared) {
    let body = Known::AgentUp(AgentUp {
        agent: LEAD.into(),
        host: "h".into(),
        kind: Some("claude".into()),
        state: AgentState::Blocked,
        pane: Some("w1:p2".into()),
    });
    post(hub, "host:h", ActorKind::Host, body);
}

/// A prompt that came up during the paste would take the Enter.
#[tokio::test]
async fn a_prompt_that_comes_up_during_the_paste_gets_no_enter() {
    let rig = rig().await;
    let mut socket = rig.pane(LEAD).await;
    rig.mux.lock().unwrap().prompts = Some(rig.hub.clone());
    say(&mut socket, json!({"type": "send", "text": "x", "n": 1})).await;
    let got = said(&mut socket).await;
    assert_eq!(got["type"], "refused", "{got}");
    assert_eq!(
        got["reason"],
        "it was pasted into the pane, but Enter was not typed: the agent waits at a prompt"
    );
    // Not the refusal that offers to send it again, which would paste it twice.
    assert_eq!(got["blocked"], Value::Null);
    assert_eq!(rig.calls().len(), 1);
    // With the person's word it is entered.
    rig.mux.lock().unwrap().prompts = Some(rig.hub.clone());
    say(
        &mut socket,
        json!({"type": "send", "text": "x", "anyway": true, "n": 2}),
    )
    .await;
    assert_eq!(said(&mut socket).await, json!({"type": "typed", "n": 2}));
    assert_eq!(rig.calls().len(), 3);
}

/// #3253: herdr keeps nothing above the screen of a program that draws on the alternate screen, so
/// what is read back is the screen again. The page is told, to say why. The word comes with the
/// look at the pane each second, which a history reads and does not make.
#[tokio::test]
async fn a_history_with_nothing_above_the_screen_says_so() {
    let rig = rig().await;
    rig.mux.lock().unwrap().above = Some(0);
    let mut socket = rig.pane(LEAD).await;
    say(&mut socket, json!({"type": "history"})).await;
    assert_eq!(said(&mut socket).await["none_above"], true);
    for (above, told) in [
        (Some(40), Value::Null),
        (Some(0), json!(true)),
        (None, Value::Null),
    ] {
        rig.mux.lock().unwrap().above = above;
        let until = Instant::now() + Duration::from_secs(10);
        loop {
            say(&mut socket, json!({"type": "history"})).await;
            if said(&mut socket).await["none_above"] == told {
                break;
            }
            assert!(Instant::now() < until, "{above:?} was never told");
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }
}

/// #3253, #2879: a phone asks for a history every 2 s in the task that types. It asks herdr for
/// the text alone: a `pane.get` that hangs delays and fails none.
#[tokio::test]
async fn a_history_waits_for_no_pane_get() {
    let rig = rig().await;
    rig.mux.lock().unwrap().above = Some(0);
    let mut socket = rig.pane(LEAD).await;
    rig.mux.lock().unwrap().hangs = Some("pane.get");
    let asked = Instant::now();
    say(&mut socket, json!({"type": "history"})).await;
    let history = said(&mut socket).await;
    assert_eq!(history["text"], "older\nlines");
    assert_eq!(history["none_above"], true, "as last seen");
    let took = asked.elapsed();
    assert!(took < Duration::from_secs(3), "{took:?}");
    rig.mux.lock().unwrap().hangs = None;
}

/// A phone's Read asks for less than the whole history.
#[tokio::test]
async fn history_is_as_long_as_asked_up_to_its_limit() {
    let rig = rig().await;
    let mut socket = rig.pane(LEAD).await;
    for (ask, lines) in [
        (json!({"type": "history"}), 2000),
        (json!({"type": "history", "lines": 200}), 200),
        (json!({"type": "history", "lines": 900_000}), 2000),
    ] {
        say(&mut socket, ask).await;
        assert_eq!(said(&mut socket).await["type"], "history");
        assert_eq!(rig.calls().last().unwrap().1["lines"], lines);
    }
}

mod orca;
mod tmux;

/// #1713: an uploaded file is pasted as a dropped one, by the hub's own path, with no Enter; a
/// name the hub does not have types nothing.
#[tokio::test]
async fn an_uploaded_file_is_pasted_as_its_path_with_no_enter() {
    let rig = rig().await;
    let files = rig.dir.path().join("up loads");
    let file = crate::files::new_name("png");
    crate::files::write_private(&files, &file, b"x").unwrap();
    rig.hub.lock().unwrap().files = Some(files.clone());
    let mut socket = rig.pane(LEAD).await;
    say(&mut socket, json!({"type": "file", "file": "../secret"})).await;
    assert_eq!(
        said(&mut socket).await,
        json!({"type": "refused", "reason": "the hub no longer has that file", "fate": "not_sent"})
    );
    say(&mut socket, json!({"type": "file", "file": file})).await;
    until("pasted", || !rig.calls().is_empty()).await;
    let calls = rig.calls();
    assert_eq!(calls.len(), 1, "{calls:?}");
    assert_eq!(calls[0].0, "pane.send_input");
    assert_eq!(calls[0].1["keys"], json!([]));
    let path = crate::files::dropped(&files.join(&file));
    assert!(path.contains("up\\ loads"), "{path}");
    assert_eq!(calls[0].1["text"], format!("{path} "));
}

/// The ping rules, on a host whose socket stops answering without closing.
#[tokio::test]
async fn a_host_whose_line_dies_silently_ends_the_view_to_be_tried_again() {
    let rig = rig_pinging(Duration::from_millis(500)).await;
    std::fs::write(rig.dir.path().join("pane-tokens"), "panes:elsewhere abc\n").unwrap();
    let dial = |path: String| {
        let mut request = format!("ws://{}{path}", rig.addr)
            .into_client_request()
            .unwrap();
        let bearer = "Bearer abc".parse().unwrap();
        request.headers_mut().insert("authorization", bearer);
        async { tokio_tungstenite::connect_async(request).await.unwrap().0 }
    };
    // Listed and not connected: tried again, not given up.
    let mut early = rig.open(FAR, Some("shared"), None).await.unwrap();
    assert_eq!(next(&mut early).await["type"], "machine");
    assert_eq!(next(&mut early).await["type"], "answers");
    let end = next(&mut early).await;
    assert!(
        end["reason"]
            .as_str()
            .unwrap()
            .contains("not connected now"),
        "{end}"
    );
    assert!(end["final"].is_null(), "{end}");

    let mut control = dial("/host/panes".into()).await;
    let (asked, mut open) = tokio::sync::mpsc::channel(1);
    tokio::spawn(async move {
        while let Some(Ok(said)) = control.next().await {
            if let Ws::Text(text) = said {
                let _ = asked
                    .send(serde_json::from_str::<Value>(&text).unwrap())
                    .await;
            }
        }
    });
    until("the host is registered", || {
        rig.hub.lock().unwrap().remote.has("elsewhere")
    })
    .await;
    let mut page = rig.open(FAR, Some("shared"), None).await.unwrap();
    assert_eq!(next(&mut page).await["type"], "machine");
    assert_eq!(next(&mut page).await["type"], "answers");
    let view = open.recv().await.unwrap()["view"]
        .as_str()
        .unwrap()
        .to_string();
    // Never read: it answers no ping.
    let _silent = dial(format!("/host/pane?view={view}")).await;
    let end = next(&mut page).await;
    assert!(
        end["reason"].as_str().unwrap().contains("was lost"),
        "{end}"
    );
    assert!(end["final"].is_null(), "{end}");
}

/// The list sends nobody to mint a token that is there: a host named in `pane-tokens` is expected
/// back for a while after the hub starts or its socket goes.
#[tokio::test]
async fn the_list_waits_for_a_named_host_before_it_says_it_is_gone() {
    let rig = rig().await;
    std::fs::write(rig.dir.path().join("pane-tokens"), "panes:elsewhere abc\n").unwrap();
    let list = format!("http://{}/board/panes", rig.addr);
    let client = reqwest::Client::new();
    let far = async || {
        let got = client
            .get(&list)
            .bearer_auth("shared")
            .send()
            .await
            .unwrap();
        got.json::<Value>().await.unwrap()["panes"][1].clone()
    };
    let is_away = async || !far().await["reason"].is_null();
    let just = far().await;
    assert!(
        just["reason"].is_null() && just.get("commands").is_none(),
        "{just}"
    );

    let mut request = format!("ws://{}/host/panes", rig.addr)
        .into_client_request()
        .unwrap();
    let bearer = "Bearer abc".parse().unwrap();
    request.headers_mut().insert("authorization", bearer);
    let (control, _) = tokio_tungstenite::connect_async(request).await.unwrap();
    until("the host is registered", || {
        rig.hub.lock().unwrap().remote.has("elsewhere")
    })
    .await;
    tokio::time::sleep(Duration::from_secs(3)).await;
    assert!(!is_away().await, "connected");
    drop(control);
    until("the socket is gone", || {
        !rig.hub.lock().unwrap().remote.has("elsewhere")
    })
    .await;
    assert!(!is_away().await, "it just left");
    tokio::time::sleep(Duration::from_secs(3)).await;
    let gone = far().await;
    let why = gone["reason"].as_str().unwrap();
    assert!(why.contains("is not connected"), "{why}");
    let commands = gone["commands"].to_string();
    assert!(
        commands.contains("panes on") && !commands.contains("mint-token"),
        "{commands}"
    );
    assert_eq!(gone["price"], crate::remote_pane::WHO_READS, "{gone}");
}

/// #2500: input reaches a host only when the view's first word from it says it types.
#[tokio::test]
async fn words_reach_another_machine_only_when_its_host_says_it_types() {
    let rig = rig().await;
    up(&rig.hub, FAR, "elsewhere", "w1:p9");
    let tokens = rig.dir.path().join("pane-tokens");
    std::fs::write(&tokens, "panes:elsewhere abc\n").unwrap();
    let dial = async |path: String| {
        let url = format!("ws://{}{path}", rig.addr);
        let mut request = url.into_client_request().unwrap();
        let bearer = "Bearer abc".parse().unwrap();
        request.headers_mut().insert("authorization", bearer);
        tokio_tungstenite::connect_async(request).await.unwrap().0
    };
    let mut control = dial("/host/panes".into()).await;
    until("the host is registered", || {
        rig.hub.lock().unwrap().remote.has("elsewhere")
    })
    .await;
    // A page and the host's end of its view.
    let view = async |control: &mut Socket| {
        let mut page = rig.open(FAR, Some("shared"), None).await.unwrap();
        assert_eq!(next(&mut page).await["type"], "machine");
        assert_eq!(next(&mut page).await["type"], "answers");
        let id = next(control).await["view"].as_str().unwrap().to_string();
        (page, dial(format!("/host/pane?view={id}")).await)
    };
    let text = json!({"type": "text", "text": "ls", "n": 1});

    // A host that shows a frame first never types, whatever it says after.
    let (mut page, mut host) = view(&mut control).await;
    let frame = json!({"type": "terminal.frame", "bytes": ""});
    say(&mut host, frame.clone()).await;
    say(&mut host, json!({"type": "typing", "on": true})).await;
    say(&mut host, json!({"type": "typed", "n": 1})).await;
    say(&mut host, frame.clone()).await;
    assert_eq!(next(&mut page).await, frame);
    assert_eq!(next(&mut page).await, frame);
    // A scroll is said to a page that only reads.
    let scrolled = json!({"type": "scrolled", "back": true});
    say(&mut host, scrolled.clone()).await;
    assert_eq!(next(&mut page).await, scrolled);
    say(&mut page, text.clone()).await;
    let no = next(&mut page).await;
    assert_eq!((&no["type"], &no["n"]), (&json!("refused"), &json!(1)));
    say(&mut host, frame.clone()).await;
    assert_eq!(next(&mut page).await, frame);

    // One that says it first: the page gets its controls and the host the words.
    let (mut page, mut host) = view(&mut control).await;
    say(&mut host, json!({"type": "typing", "on": true})).await;
    let machine = next(&mut page).await;
    assert_eq!(
        machine,
        json!({"type": "machine", "host": "elsewhere", "typing": true})
    );
    assert_eq!(next(&mut page).await, json!({"type": "composes"}));
    assert_eq!(next(&mut page).await["type"], "newline");
    // Until its first beat the hub passes nothing on.
    say(&mut page, text.clone()).await;
    let no = next(&mut page).await;
    assert_eq!((&no["type"], &no["n"]), (&json!("refused"), &json!(1)));
    let beat = json!({"type": "beat", "at": 7});
    say(&mut host, beat.clone()).await;
    assert_eq!(next(&mut page).await, beat);
    say(&mut page, json!({"type": "history"})).await;
    let no = next(&mut page).await;
    assert!(no["type"] == "refused" && no["n"].is_null(), "{no}");
    say(&mut page, text.clone()).await;
    // The first thing the host gets: what the hub refused never left it.
    assert_eq!(next(&mut host).await, text);
    say(&mut host, json!({"type": "typed", "n": 1})).await;
    assert_eq!(next(&mut page).await, json!({"type": "typed", "n": 1}));
    // A name goes only to a host that said it remembers, and with it who opened the page, which
    // is not the page's to say.
    let name = json!({"type": "name", "name": "p", "sent": 1, "ended": 1, "beat": 7, "after": 2, "by": "a phone"});
    say(&mut page, name.clone()).await;
    let no = next(&mut page).await;
    assert!(no["type"] == "refused" && no["n"].is_null(), "{no}");
    let remembers = json!({"type": "remembers"});
    say(&mut host, remembers.clone()).await;
    assert_eq!(next(&mut page).await, remembers);
    say(&mut page, name).await;
    let got = next(&mut host).await;
    assert_eq!((&got["name"], &got["by"]), (&json!("p"), &json!("board")));
    assert_eq!((&got["beat"], &got["after"]), (&json!(7), &json!(2)));
    let named = json!({"type": "named", "on": true, "known": false});
    say(&mut host, named.clone()).await;
    assert_eq!(next(&mut page).await, named);
    // What the host never gets is refused under its number: it finds a hole there.
    say(&mut page, json!({"type": "file", "file": "f", "n": 2})).await;
    let no = next(&mut page).await;
    assert_eq!((&no["from"], &no["n"]), (&json!(2), &json!(2)));
    say(&mut page, json!({"type": "heard", "n": 2})).await;
    assert_eq!(next(&mut host).await, json!({"type": "heard", "n": 2}));

    // Another view of the same host, as after a reconnect: what one view was told holds for no
    // other. Every kind of input is refused under its number, before the host dials and after.
    drop((page, host));
    let inputs = [
        json!({"type": "text", "text": "ls", "n": 1}),
        json!({"type": "paste", "text": "ls", "n": 2}),
        json!({"type": "key", "key": "up", "n": 3}),
        json!({"type": "send", "text": "ls", "files": [], "n": 4}),
    ];
    let refused = async |page: &mut Socket| {
        for input in &inputs {
            say(page, input.clone()).await;
            let no = next(page).await;
            assert_eq!((&no["type"], &no["n"]), (&json!("refused"), &input["n"]));
            assert!(no["reason"].is_string(), "{no}");
        }
    };
    let mut page = rig.open(FAR, Some("shared"), None).await.unwrap();
    assert_eq!(next(&mut page).await["type"], "machine");
    assert_eq!(next(&mut page).await["type"], "answers");
    let id = next(&mut control).await["view"]
        .as_str()
        .unwrap()
        .to_string();
    refused(&mut page).await;
    let mut host = dial(format!("/host/pane?view={id}")).await;
    refused(&mut page).await;
    // The frame is the next the page gets, and nothing reached the host.
    say(&mut host, frame.clone()).await;
    assert_eq!(next(&mut page).await, frame);
    let quiet = tokio::time::timeout(Duration::from_millis(500), async {
        loop {
            if let Some(Ok(Ws::Text(t))) = host.next().await {
                return t;
            }
        }
    });
    assert!(quiet.await.is_err(), "the host got input");

    // Its token taken away: the view ends and nothing more is passed.
    let (mut page, mut host) = view(&mut control).await;
    say(&mut host, json!({"type": "typing", "on": true})).await;
    for _ in 0..3 {
        next(&mut page).await;
    }
    say(&mut host, json!({"type": "beat", "at": 7})).await;
    next(&mut page).await;
    std::fs::write(&tokens, "").unwrap();
    say(&mut page, text).await;
    let end = next(&mut page).await;
    assert_eq!(
        (&end["type"], &end["final"]),
        (&json!("gone"), &json!(true))
    );
    assert_eq!(next(&mut host).await, Value::Null);
}

/// The next message that is not a frame: a scroll is said whenever the check finds it. A machine
/// too slow for a check in time says so between any two others.
async fn said(socket: &mut Socket) -> Value {
    loop {
        let v = word(socket).await;
        if v["type"] != "stale" {
            return v;
        }
    }
}

/// The same with the word that the view may be old.
async fn word(socket: &mut Socket) -> Value {
    loop {
        let v = next(socket).await;
        if v["type"] != "terminal.frame" {
            return v;
        }
    }
}

fn methods(rig: &Rig) -> Vec<String> {
    rig.calls().into_iter().map(|c| c.0).collect()
}

/// #2500: a pane scrolled back in herdr shows its old screen, and what was typed went unseen.
#[tokio::test]
async fn a_pane_scrolled_back_is_said_and_brought_down_before_what_is_typed() {
    let rig = rig().await;
    rig.mux.lock().unwrap().scrolled.0 = 1157;
    let mut socket = rig.open(LEAD, Some("shared"), None).await.unwrap();
    hello(&mut socket).await;
    assert_eq!(
        next(&mut socket).await,
        json!({"type": "scrolled", "back": true})
    );
    assert_eq!(next(&mut socket).await["type"], "terminal.frame");
    // Only watching never scrolls.
    tokio::time::sleep(CHECK * 4).await;
    assert!(rig.calls().is_empty(), "{:?}", rig.calls());
    say(&mut socket, json!({"type": "text", "text": "a", "n": 1})).await;
    loop {
        if said(&mut socket).await == json!({"type": "scrolled", "back": false}) {
            break;
        }
    }
    // The view's own check may tell of the scroll before the key is written.
    until("the key is written", || rig.calls().len() == 2).await;
    assert_eq!(methods(&rig), ["pane.scroll", "pane.send_text"]);
    assert_eq!(rig.calls()[0].1["offset_from_bottom"], 0);
    // At the end already: no call of its own for the next key.
    say(&mut socket, json!({"type": "key", "key": "up", "n": 2})).await;
    until("the key is written", || rig.calls().len() == 3).await;
    assert_eq!(methods(&rig)[2], "pane.send_keys");

    // Scrolled at the machine while the view is open, then the composer's message.
    rig.mux.lock().unwrap().scrolled.0 = 40;
    loop {
        if said(&mut socket).await == json!({"type": "scrolled", "back": true}) {
            break;
        }
    }
    say(&mut socket, json!({"type": "send", "text": "go", "n": 3})).await;
    until("the message is written", || rig.calls().len() == 6).await;
    assert_eq!(
        methods(&rig)[3..],
        ["pane.scroll", "pane.send_input", "pane.send_text"]
    );
}

#[tokio::test]
async fn a_pane_that_herdr_does_not_scroll_down_is_not_typed_into_unseen() {
    let rig = rig().await;
    rig.mux.lock().unwrap().scrolled = (3, true);
    let mut socket = rig.open(LEAD, Some("shared"), None).await.unwrap();
    hello(&mut socket).await;
    assert_eq!(said(&mut socket).await["type"], "scrolled");
    for (n, input) in [
        json!({"type": "text", "text": "a"}),
        json!({"type": "paste", "text": "a"}),
        json!({"type": "send", "text": "a"}),
    ]
    .into_iter()
    .enumerate()
    {
        let mut input = input;
        input["n"] = json!(n + 1);
        say(&mut socket, input).await;
        let answer = said(&mut socket).await;
        assert_eq!(answer["type"], "refused", "{answer}");
        assert_eq!(answer["n"], n + 1);
    }
    assert!(
        methods(&rig).iter().all(|m| m == "pane.scroll"),
        "{:?}",
        methods(&rig)
    );
}

/// A browser's way to the hub whose bytes can be held and let go later: a line that stalls, or
/// a phone that sleeps.
async fn stalling(
    to: std::net::SocketAddr,
) -> (std::net::SocketAddr, Arc<std::sync::atomic::AtomicBool>) {
    use std::sync::atomic::{AtomicBool, Ordering};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let held = Arc::new(AtomicBool::new(false));
    let holds = held.clone();
    tokio::spawn(async move {
        while let Ok((near, _)) = listener.accept().await {
            let far = tokio::net::TcpStream::connect(to).await.unwrap();
            let (mut near_in, mut near_out) = near.into_split();
            let (mut far_in, mut far_out) = far.into_split();
            tokio::spawn(async move { tokio::io::copy(&mut far_in, &mut near_out).await });
            let holds = holds.clone();
            tokio::spawn(async move {
                let mut buf = [0; 4096];
                while let Ok(n @ 1..) = near_in.read(&mut buf).await {
                    while holds.load(Ordering::SeqCst) {
                        tokio::time::sleep(Duration::from_millis(50)).await;
                    }
                    if far_out.write_all(&buf[..n]).await.is_err() {
                        break;
                    }
                }
            });
        }
    });
    (addr, held)
}

/// The hub's beat on a view of its own pane, past what else comes.
async fn hubs_beat(socket: &mut Socket) -> u64 {
    loop {
        let v = raw(socket).await;
        if v["type"] == "beat" {
            return v["at"].as_u64().unwrap();
        }
    }
}

/// #2632: what a stalled browser leg hands over later is not typed.
#[tokio::test]
async fn a_key_held_on_the_way_is_not_typed_late() {
    let mut rig = rig().await;
    let (near, held) = stalling(rig.addr).await;
    rig.addr = near;
    let mut socket = rig.open(LEAD, Some("shared"), None).await.unwrap();
    hello(&mut socket).await;
    let holds = |on| held.store(on, std::sync::atomic::Ordering::SeqCst);
    // A tab from before the beats sends none and is typed, stalled or not.
    say(
        &mut socket,
        json!({"type": "text", "text": "old-tab", "n": 1}),
    )
    .await;
    assert_eq!(said(&mut socket).await, json!({"type": "typed", "n": 1}));
    let beat = hubs_beat(&mut socket).await;
    holds(true);
    say(
        &mut socket,
        json!({"type": "text", "text": "late", "n": 2, "beat": beat}),
    )
    .await;
    let send = json!({"type": "send", "text": "late message", "files": [], "n": 3, "beat": beat});
    say(&mut socket, send).await;
    tokio::time::sleep(Duration::from_secs(6)).await;
    holds(false);
    for n in [2, 3] {
        let no = said(&mut socket).await;
        assert_eq!(
            (&no["type"], &no["n"], &no["reason"]),
            (&json!("refused"), &json!(n), &json!("it came too late"))
        );
    }
    // With the newest beat it is typed again.
    let beat = loop {
        let at = hubs_beat(&mut socket).await;
        if crate::pane_input::wall_ms() - at < 2_000 {
            break at;
        }
    };
    say(
        &mut socket,
        json!({"type": "text", "text": "again", "n": 4, "beat": beat}),
    )
    .await;
    assert_eq!(said(&mut socket).await, json!({"type": "typed", "n": 4}));
    let typed: Vec<_> = rig
        .calls()
        .into_iter()
        .map(|(_, v)| v["text"].clone())
        .collect();
    assert_eq!(typed, [json!("old-tab"), json!("again")]);
}

/// #2500: a host of this computer under another name. Its seats follow this machine's own
/// rules, typing with no switch included, and no longer than that host runs.
#[tokio::test]
async fn a_host_of_this_computer_under_another_name_opens_here_while_it_runs() {
    let rig = rig().await;
    let data = rig.dir.path().join("data");
    let far = async || {
        let panes = rig.hub.lock().unwrap().local.clone();
        super::is_here(&panes, "elsewhere")
    };
    let flags = Default::default();
    let soon = Duration::from_millis(20);
    crate::fleet_config::hold_flags(&data, &flags, "another", "http://127.0.0.1:1", soon).await;
    assert!(!far().await, "another name than the one said stays far");

    // Its own lock: the one above is held for as long as this process runs.
    let data = rig.dir.path().join("data2");
    rig.hub.lock().unwrap().local.data = Some(data.clone());
    let lock = crate::fleet_config::note_flags(&data, &flags)
        .await
        .unwrap();
    crate::fleet_config::note_here(&data, "elsewhere", "http://127.0.0.1:1").unwrap();
    let mut socket = rig.open(FAR, Some("shared"), None).await.unwrap();
    hello(&mut socket).await;
    say(&mut socket, json!({"type": "text", "text": "hi", "n": 1})).await;
    loop {
        let said = next(&mut socket).await;
        if said == json!({"type": "typed", "n": 1}) {
            break;
        }
        assert_eq!(said["type"], "terminal.frame", "{said}");
    }
    assert!(!rig.calls().is_empty());

    drop(lock);
    loop {
        let said = next(&mut socket).await;
        if said["type"] == "gone" {
            let why = said["reason"].as_str().unwrap();
            assert!(why.contains("another computer"), "{why}");
            break;
        }
    }
}

impl Rig {
    /// herdr's socket is away, as a bridge between two starts, or back: no connection is made.
    fn away(&self, away: bool) {
        let (here, there) = (self.dir.path().join("h.sock"), self.dir.path().join("off"));
        let (from, to) = if away { (here, there) } else { (there, here) };
        std::fs::rename(from, to).unwrap();
    }

    /// What was typed, a call after the other.
    fn typed(&self) -> String {
        let of = |(_, v): (String, Value)| match v["keys"][0].as_str() {
            Some(key) => format!("<{key}>"),
            None => v["text"].as_str().unwrap_or_default().to_string(),
        };
        self.calls().into_iter().map(of).collect()
    }
}

/// Past everything until `n` is confirmed; a refusal on the way fails the test.
async fn typed_up_to(socket: &mut Socket, n: u64) {
    loop {
        let said = said(socket).await;
        assert!(!said.is_null(), "the view ended before {n}");
        assert_ne!(said["type"], "refused", "{said}");
        if said["type"] == "typed" && said["n"] == n {
            return;
        }
    }
}

/// #2879: a call that never reached herdr is made again, and no later key goes past it.
#[tokio::test]
async fn keys_typed_while_herdr_is_away_for_a_moment_arrive_once_and_in_order() {
    let rig = rig().await;
    let mut socket = rig.pane(LEAD).await;
    let (mut n, mut expected) = (0, String::new());
    for round in 0..4 {
        // With the check's answer lost in the middle too: it types nothing, so it is asked again.
        rig.mux.lock().unwrap().lost.insert("agent.get", round % 2);
        for i in 0..24 {
            match i {
                8 => rig.away(true),
                16 => rig.away(false),
                _ => {}
            }
            n += 1;
            let input = match i % 6 {
                3 => json!({"type": "key", "key": "up", "n": n}),
                5 => json!({"type": "text", "text": "\r", "n": n}),
                _ => json!({"type": "text", "text": format!("{n},"), "n": n}),
            };
            expected += &match i % 6 {
                3 => "<up>".to_string(),
                5 => "\r".to_string(),
                _ => format!("{n},"),
            };
            say(&mut socket, input).await;
            tokio::time::sleep(Duration::from_millis(30)).await;
        }
        typed_up_to(&mut socket, n).await;
    }
    assert_eq!(rig.typed(), expected);
}

/// #2879: herdr typed it and only its answer was lost.
#[tokio::test]
async fn a_key_whose_answer_was_lost_is_typed_once_and_said_as_perhaps_arrived() {
    let rig = rig().await;
    let mut socket = rig.pane(LEAD).await;
    for (n, method, input) in [
        (
            1,
            "pane.send_text",
            json!({"type": "text", "text": "a", "n": 1}),
        ),
        (
            2,
            "pane.send_input",
            json!({"type": "paste", "text": "b", "n": 2}),
        ),
        (
            3,
            "pane.send_keys",
            json!({"type": "key", "key": "up", "n": 3}),
        ),
    ] {
        rig.mux.lock().unwrap().lost.insert(method, 1);
        say(&mut socket, input).await;
        let no = said(&mut socket).await;
        assert_eq!(no["fate"], "may_have_arrived", "{no}");
        assert_eq!((&no["from"], &no["n"]), (&json!(n), &json!(n)), "{no}");
        assert_eq!(no["type"], "refused", "a page from before says its reason");
    }
    say(&mut socket, json!({"type": "text", "text": "c", "n": 4})).await;
    typed_up_to(&mut socket, 4).await;
    let calls = rig.calls().len();
    assert_eq!((rig.typed().as_str(), calls), ("ab<up>c", 4));
}

/// #2879: the tries end after a second, for all that waits behind the call too.
#[tokio::test]
async fn with_herdr_away_every_waiting_key_is_named_as_not_sent_after_one_second() {
    let rig = rig().await;
    let mut socket = rig.pane(LEAD).await;
    rig.away(true);
    let started = Instant::now();
    for n in 1..=60 {
        // An Enter is a write of its own, so these are 40 writes.
        let text = if n % 3 == 0 { "\r" } else { "x" };
        say(&mut socket, json!({"type": "text", "text": text, "n": n})).await;
    }
    let mut named = Vec::new();
    while named.last() != Some(&60) {
        let no = said(&mut socket).await;
        assert_eq!(
            (&no["type"], &no["fate"]),
            (&json!("refused"), &json!("not_sent"))
        );
        named.extend(no["from"].as_u64().unwrap()..=no["n"].as_u64().unwrap());
    }
    let took = started.elapsed();
    assert_eq!(named, (1..=60).collect::<Vec<_>>());
    assert!(took >= Duration::from_millis(800), "tried again: {took:?}");
    assert!(
        took < Duration::from_secs(4),
        "not a second for each: {took:?}"
    );
    rig.away(false);
    say(
        &mut socket,
        json!({"type": "text", "text": "back", "n": 61}),
    )
    .await;
    typed_up_to(&mut socket, 61).await;
    assert_eq!(rig.typed(), "back");
}

/// #2879: herdr takes the check and never answers it.
#[tokio::test]
async fn a_check_that_hangs_holds_the_typing_for_one_second_and_not_longer() {
    let rig = rig().await;
    let mut socket = rig.pane(LEAD).await;
    rig.mux.lock().unwrap().stuck = Duration::from_secs(600);
    let started = Instant::now();
    say(
        &mut socket,
        json!({"type": "send", "text": "words", "n": 1}),
    )
    .await;
    say(&mut socket, json!({"type": "text", "text": "\r", "n": 2})).await;
    let reasons = [
        "the check of the pane was not answered in time",
        "what was typed before it did not go through",
    ];
    for (n, reason) in (1..).zip(reasons) {
        let no = said(&mut socket).await;
        let expected =
            json!({"type": "refused", "reason": reason, "from": n, "n": n, "fate": "not_sent"});
        assert_eq!(no, expected);
    }
    let took = started.elapsed();
    assert!(
        took >= TRIES_OF_A_WRITE && took < 3 * TRIES_OF_A_WRITE,
        "{took:?}"
    );
    assert!(rig.calls().is_empty());
}

/// What `pane_input` gives a write.
const TRIES_OF_A_WRITE: Duration = Duration::from_millis(1_000);

/// #2879: a check that fails says that the view may be old; only a long failure ends it.
#[tokio::test]
async fn a_view_outlives_a_failed_check_and_ends_when_none_is_good_or_the_pane_is_gone() {
    let rig = rig().await;
    let mut socket = rig.pane(LEAD).await;
    let stale = |on| json!({"type": "stale", "on": on});
    rig.mux.lock().unwrap().lost.insert("pane.process_info", 2);
    assert_eq!(word(&mut socket).await, stale(true));
    assert_eq!(word(&mut socket).await, stale(false));
    // Away for longer than a view waits.
    rig.away(true);
    let since = Instant::now();
    assert_eq!(word(&mut socket).await, stale(true));
    assert_eq!(word(&mut socket).await["type"], "gone");
    assert!(
        since.elapsed() >= Duration::from_secs(2),
        "not at the first"
    );
    rig.away(false);

    let mut socket = rig.pane(LEAD).await;
    rig.mux.lock().unwrap().closed = true;
    let end = word(&mut socket).await;
    assert_eq!(end, json!({"type": "gone", "reason": "the pane is closed"}));
}

/// #2879: a herdr that restarted gives the pane's name to another terminal, with an agent of the
/// same name in it.
#[tokio::test]
async fn nothing_is_typed_into_another_terminal_under_the_panes_name() {
    let rig = rig().await;
    let mut socket = rig.pane(LEAD).await;
    // Before the first key: the terminal is known since the view began.
    rig.mux.lock().unwrap().terminal = "t2";
    say(&mut socket, json!({"type": "text", "text": "a", "n": 1})).await;
    assert_eq!(
        said(&mut socket).await,
        json!({"type": "refused", "reason": "the pane was replaced", "from": 1, "n": 1, "fate": "not_sent"})
    );
    assert!(rig.calls().is_empty());
    rig.mux.lock().unwrap().terminal = "t1";
    say(&mut socket, json!({"type": "text", "text": "b", "n": 2})).await;
    typed_up_to(&mut socket, 2).await;
    assert_eq!(rig.typed(), "b");
}

/// #2879: herdr took a key and never answers. It may have arrived; what waited behind it is not
/// typed, as its writer had not seen the gap.
#[tokio::test]
async fn a_write_that_hangs_is_given_up_in_time_with_all_that_waits_behind_it() {
    let rig = rig().await;
    let mut socket = rig.pane(LEAD).await;
    rig.mux.lock().unwrap().hangs = Some("pane.send_text");
    let started = Instant::now();
    say(&mut socket, json!({"type": "text", "text": "a", "n": 1})).await;
    until("the key is there", || rig.typed() == "a").await;
    say(&mut socket, json!({"type": "text", "text": "\r", "n": 2})).await;
    for (n, fate) in [(1, "may_have_arrived"), (2, "not_sent")] {
        let no = said(&mut socket).await;
        assert_eq!((&no["n"], &no["fate"]), (&json!(n), &json!(fate)), "{no}");
    }
    let took = started.elapsed();
    assert!(
        took >= TRIES_OF_A_WRITE && took < 2 * TRIES_OF_A_WRITE,
        "{took:?}"
    );
    assert_eq!(rig.typed(), "a");
}

/// Letters, an Enter, a digit, an arrow and a message typed while herdr is away for longer than
/// the gap in which a question is not known yet; `back` is what is there when it is back.
async fn held_until(rig: &Rig, socket: &mut Socket, back: impl FnOnce(&mut Mux)) {
    rig.away(true);
    for input in [
        json!({"type": "text", "text": "yes", "n": 1}),
        json!({"type": "text", "text": "\r", "n": 2}),
        json!({"type": "text", "text": "1", "n": 3}),
        json!({"type": "key", "key": "down", "n": 4}),
        json!({"type": "send", "text": "go", "anyway": true, "n": 5}),
    ] {
        say(socket, input).await;
    }
    tokio::time::sleep(Duration::from_millis(250)).await;
    back(&mut rig.mux.lock().unwrap());
    rig.away(false);
}

/// Every held key up to 5 is named as not sent, with `reason`.
async fn none_is_typed(rig: &Rig, socket: &mut Socket, reason: &str, of: &str) {
    let mut named = Vec::new();
    while named.last() != Some(&5) {
        let no = said(socket).await;
        assert_eq!(
            (&no["type"], &no["fate"]),
            (&json!("refused"), &json!("not_sent")),
            "{of}: {no}"
        );
        // The page shows the last one.
        assert_eq!(no["reason"], reason, "{of}");
        named.extend(no["from"].as_u64().unwrap()..=no["n"].as_u64().unwrap());
    }
    assert_eq!(named, [1, 2, 3, 4, 5], "{of}");
    assert_eq!(rig.typed(), "", "{of}");
}

const ASKED: &str = "the pane did not answer for a moment and the agent asks something now: \
                     look, then type it again";

/// #2879: one of each shape that `dialog_open` knows; its own tests hold the variants.
#[tokio::test]
async fn what_was_held_is_not_typed_into_a_question_on_the_screen() {
    // At the top of a tall pane, its cursor on no number (#3035).
    let tall = format!(
        "Which base?\n  1. main\n  2. dev\n❯ Submit\n\n\
         Enter to select · ↑/↓ to navigate · Esc to cancel{}",
        "\n".repeat(40)
    );
    for screen in [
        &tall,
        "Do you want to proceed?\n❯ 1. Yes\n  2. No",
        "Do you want to proceed?\n› 2) No",
        "Would you like to run the following command?\n\n  $ touch a\n\n› 1. Yes, proceed (y)\n  \
         2. No, and tell Codex what to do differently (esc)\n\n  Press enter to confirm or esc to cancel",
        "│ Which?\n│ Enter to select · ↑/↓ to navigate · Esc to cancel",
        "Allow it?\nEsc to cancel",
        "Which?\n  A\n\n↑/↓ to navigate · enter to select · esc to cancel",
        "Which?\n  A\n\nenter to select · esc to cancel",
        "Which?\n  A\n\nenter to submit · esc to cancel",
        "Which?\n  A\n\nenter to confirm · esc to cancel",
        "Which?\n  A\n\nspace to toggle · enter to submit ·\n esc to cancel\n\n\n",
    ] {
        let rig = rig().await;
        let mut socket = rig.pane(LEAD).await;
        held_until(&rig, &mut socket, |mux| mux.screen = screen.into()).await;
        none_is_typed(&rig, &mut socket, ASKED, screen).await;
    }
}

/// #2879: a question of a shape that the screen's rules do not know is told by herdr or by the
/// hub's state, both later than it is on the screen.
#[tokio::test]
async fn what_was_held_waits_for_the_late_word_of_a_question_of_unknown_shape() {
    const UNKNOWN: &str = "Shall I? [y/N]";
    let late = Duration::from_millis(100);
    {
        let rig = rig().await;
        let mut socket = rig.pane(LEAD).await;
        held_until(&rig, &mut socket, |mux| mux.screen = UNKNOWN.into()).await;
        tokio::time::sleep(late).await;
        rig.mux.lock().unwrap().status = "blocked";
        none_is_typed(&rig, &mut socket, ASKED, "herdr's word").await;
    }
    let rig = rig().await;
    let mut socket = rig.pane(LEAD).await;
    held_until(&rig, &mut socket, |mux| mux.screen = UNKNOWN.into()).await;
    tokio::time::sleep(late).await;
    blocked(&rig.hub);
    none_is_typed(&rig, &mut socket, ASKED, "the hub's state").await;
}

/// #2879: with no question, all of it arrives, in order, and only after the wait; what is typed
/// live next is not held.
#[tokio::test]
async fn what_was_held_is_typed_into_a_pane_that_stays_without_a_question() {
    let rig = rig().await;
    let mut socket = rig.pane(LEAD).await;
    held_until(&rig, &mut socket, |mux| mux.screen = "❯ ".into()).await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(
        rig.typed(),
        "",
        "not before the pane was free for long enough"
    );
    typed_up_to(&mut socket, 5).await;
    assert_eq!(rig.typed(), "yes\r1<down>go\r");
    // The person sees the question now and answers it.
    rig.mux.lock().unwrap().screen = "Sure?\n❯ 1. Yes".into();
    say(&mut socket, json!({"type": "text", "text": "1", "n": 6})).await;
    typed_up_to(&mut socket, 6).await;
}

/// #2879: one lost call is no outage: the answer to a question that was known goes in, with what
/// was typed right behind it.
#[tokio::test]
async fn an_answer_that_waited_only_for_a_moment_is_typed_into_the_question_it_answers() {
    let rig = rig().await;
    let mut socket = rig.pane(LEAD).await;
    blocked(&rig.hub);
    {
        let mut mux = rig.mux.lock().unwrap();
        mux.screen = "Sure?\n❯ 1. Yes".into();
        mux.status = "blocked";
        mux.lost.insert("agent.get", 1);
    }
    say(&mut socket, json!({"type": "text", "text": "1", "n": 1})).await;
    say(&mut socket, json!({"type": "text", "text": "\r", "n": 2})).await;
    typed_up_to(&mut socket, 2).await;
    assert_eq!(rig.typed(), "1\r");
}

/// #2879: a question that came up while a key waited for a moment, and that nobody told the hub
/// of yet, is not answered by it, nor by what was typed behind it.
#[tokio::test]
async fn a_key_that_waited_for_a_moment_is_not_typed_into_a_question_that_came_up_meanwhile() {
    let rig = rig().await;
    let mut socket = rig.pane(LEAD).await;
    rig.away(true);
    say(&mut socket, json!({"type": "text", "text": "\r", "n": 1})).await;
    say(&mut socket, json!({"type": "text", "text": "1", "n": 2})).await;
    tokio::time::sleep(Duration::from_millis(20)).await;
    rig.mux.lock().unwrap().screen = "Sure?\n❯ 1. Yes".into();
    rig.away(false);
    for (n, reason) in [(1, ASKED), (2, ASKED)] {
        assert_eq!(
            said(&mut socket).await,
            json!({"type": "refused", "reason": reason, "from": n, "n": n, "fate": "not_sent"})
        );
    }
    assert_eq!(rig.typed(), "");
    // Typed live, with the question seen.
    say(&mut socket, json!({"type": "text", "text": "1", "n": 3})).await;
    typed_up_to(&mut socket, 3).await;
    assert_eq!(rig.typed(), "1");
}

/// A page that gives its name, as pull request 4 of #2879 will have it.
struct Named {
    socket: Socket,
    beat: u64,
}

impl Named {
    /// On a new socket; and whether the hub knew the name.
    async fn on(rig: &Rig, agent: &str, name: &str, sent: u64, ended: u64) -> (Named, bool) {
        let mut socket = rig.open(agent, Some("shared"), None).await.unwrap();
        let beat = hubs_beat(&mut socket).await;
        let hello = json!({"type": "name", "name": name, "sent": sent, "ended": ended, "beat": beat, "after": 0});
        say(&mut socket, hello).await;
        loop {
            let v = next(&mut socket).await;
            assert!(!v.is_null(), "the hub closed it");
            if v["type"] == "named" {
                assert_eq!(v["on"], true);
                return (Named { socket, beat }, v["known"] == true);
            }
        }
    }

    async fn types(&mut self, n: u64, text: &str, kept: bool) {
        let after = crate::pane_input::wall_ms().saturating_sub(self.beat);
        let mut input = json!({"type": "text", "text": text, "n": n});
        input["beat"] = self.beat.into();
        input["after"] = after.into();
        input["kept"] = kept.into();
        say(&mut self.socket, input).await;
    }

    /// The next end that is said, as `typed 3` or `2-3 not_sent`.
    async fn end(&mut self) -> String {
        loop {
            let v = said(&mut self.socket).await;
            match v["type"].as_str() {
                Some("typed") => return format!("typed {}", v["n"]),
                Some("refused") => {
                    return format!("{}-{} {}", v["from"], v["n"], v["fate"].as_str().unwrap());
                }
                Some(_) => {}
                None => return "closed".into(),
            }
        }
    }
}

/// #2879: the answer was lost with the socket, and the page sends it again on the next one.
#[tokio::test]
async fn what_a_named_page_sends_again_on_a_new_socket_is_typed_once() {
    let rig = rig().await;
    let (mut page, known) = Named::on(&rig, LEAD, "p", 0, 0).await;
    assert!(!known);
    page.types(1, "a", false).await;
    until("typed", || rig.typed() == "a").await;
    drop(page);
    let (mut page, known) = Named::on(&rig, LEAD, "p", 1, 0).await;
    assert!(known);
    page.types(1, "a", true).await;
    page.types(2, "b", true).await;
    while page.end().await != "typed 2" {}
    assert_eq!(rig.typed(), "ab");
}

/// It has the numbers of nobody else: another agent, another life, another terminal.
#[tokio::test]
async fn a_name_is_known_only_where_it_was_given() {
    let rig = rig().await;
    let (mut page, _) = Named::on(&rig, LEAD, "p", 0, 0).await;
    page.types(1, "a", false).await;
    assert_eq!(page.end().await, "typed 1");
    assert!(!Named::on(&rig, COORD, "p", 0, 0).await.1, "another agent");
    assert!(Named::on(&rig, LEAD, "p", 1, 1).await.1);
    rig.mux.lock().unwrap().terminal = "t2";
    assert!(
        !Named::on(&rig, LEAD, "p", 1, 1).await.1,
        "another terminal"
    );
    let down = crate::event::AgentDown {
        agent: LEAD.into(),
        reason: None,
        session: None,
    };
    post(&rig.hub, "host:h", ActorKind::Host, Known::AgentDown(down));
    up(&rig.hub, LEAD, "h", "w1:p2");
    assert!(!Named::on(&rig, LEAD, "p", 1, 1).await.1, "another life");
}

/// #2879: a page holds what was typed while its line was cut, and may be back before its board
/// says that the agent was replaced. Of a pane here and of one on another computer.
#[tokio::test]
async fn a_page_opened_for_another_life_is_told_so_for_good_and_types_nothing() {
    let rig = rig().await;
    let life = |agent: &str| rig.hub.lock().unwrap().state.agents[agent].life.clone();
    for (agent, host, pane) in [(LEAD, "h", "w1:p2"), (FAR, "elsewhere", "w9:p1")] {
        up(&rig.hub, agent, host, pane);
        role(&rig.hub, agent, Level::DomainLead, Some("pay"));
        let first = life(agent);
        let of = |life: &str| format!("{agent}&life={}", life.replace('+', "%2B"));
        let own = of(&first);
        let mut open = rig.open(&own, Some("shared"), None).await.unwrap();
        assert_ne!(next(&mut open).await["type"], "gone", "{agent}: its own");
        let down = crate::event::AgentDown {
            agent: agent.into(),
            reason: None,
            session: None,
        };
        post(
            &rig.hub,
            &format!("host:{host}"),
            ActorKind::Host,
            Known::AgentDown(down),
        );
        up(&rig.hub, agent, host, pane);
        assert_ne!(life(agent), first);
        let mut late = rig.open(&own, Some("shared"), None).await.unwrap();
        assert_eq!(
            next(&mut late).await,
            json!({"type": "gone", "reason": "the agent was replaced", "final": true})
        );
        assert!(next(&mut late).await.is_null(), "{agent}: and closed");
        // One from before says no life, and opens as it did.
        let mut older = rig.open(agent, Some("shared"), None).await.unwrap();
        assert_ne!(
            next(&mut older).await["type"],
            "gone",
            "{agent}: an older page"
        );
    }
    assert_eq!(rig.typed(), "");
}

/// As after a hub that was killed: what has no answer may have arrived, and nothing is typed
/// until the page says that it knows.
#[tokio::test]
async fn an_unknown_name_with_something_unanswered_types_nothing_until_it_is_heard() {
    let rig = rig().await;
    let (mut page, known) = Named::on(&rig, LEAD, "p", 5, 3).await;
    assert!(!known);
    page.types(6, "x", true).await;
    while page.end().await != "6-6 not_sent" {}
    say(&mut page.socket, json!({"type": "heard", "n": 6})).await;
    page.types(7, "y", false).await;
    while page.end().await != "typed 7" {}
    assert_eq!(rig.typed(), "y");
}

/// The page's socket broke before it heard that the name was not known. The name is known now, and
/// what nobody knows the end of is still not called typed.
#[tokio::test]
async fn what_an_unknown_name_left_open_is_named_again_and_never_called_typed() {
    let rig = rig().await;
    drop(Named::on(&rig, LEAD, "p", 5, 3).await);
    let (mut page, known) = Named::on(&rig, LEAD, "p", 5, 3).await;
    assert!(known);
    assert_eq!(page.end().await, "4-5 may_have_arrived");
    assert_eq!(
        page.end().await,
        "typed 5",
        "after it: all up to 5 is settled"
    );
    page.types(4, "x", true).await;
    assert_eq!(page.end().await, "4-4 may_have_arrived");
    assert_eq!(rig.typed(), "");
}

/// A name of one page does not stop the other ways to use its socket.
#[tokio::test]
async fn a_named_page_still_reads_the_history_and_a_page_without_a_name_types() {
    let rig = rig().await;
    let (mut page, _) = Named::on(&rig, LEAD, "p", 0, 0).await;
    say(&mut page.socket, json!({"type": "history"})).await;
    while next(&mut page.socket).await["type"] != "history" {}
    let mut plain = rig.pane(LEAD).await;
    say(&mut plain, json!({"type": "text", "text": "a", "n": 1})).await;
    assert_eq!(said(&mut plain).await, json!({"type": "typed", "n": 1}));
}

/// The hub ends in order, and the next one begins with no names.
async fn starts_again(rig: &Rig) {
    let ends = rig.hub.lock().unwrap().pane_names.ends.clone();
    ends.last_word().await;
    rig.hub.lock().unwrap().pane_names = Default::default();
}

/// #2879: the call under way ends and is said; what waited behind it was not typed, and the page
/// is told up to where all is settled.
#[tokio::test]
async fn a_hub_that_ends_in_order_says_up_to_where_all_is_settled() {
    let rig = rig().await;
    let (mut page, _) = Named::on(&rig, LEAD, "p", 0, 0).await;
    rig.mux.lock().unwrap().hangs = Some("pane.send_text");
    page.types(1, "\r", false).await;
    until("the first call is under way", || rig.typed() == "\r").await;
    page.types(2, "b", false).await;
    // Read in turn, so its answer says that the second key was read too.
    say(&mut page.socket, json!({"type": "probe", "n": 3})).await;
    while next(&mut page.socket).await != json!({"type": "probed", "n": 3}) {}
    // The call ends only once the hub does.
    let ends = rig.hub.lock().unwrap().pane_names.ends.clone();
    let answers = async {
        until("the hub ends", || ends.is_ending()).await;
        rig.mux.lock().unwrap().hangs = None;
    };
    tokio::join!(starts_again(&rig), answers);
    assert_eq!(page.end().await, "typed 1");
    assert_eq!(next_last(&mut page).await, Some(1));
    // The page sends the rest to the next hub, which does not know the name.
    let (mut page, known) = Named::on(&rig, LEAD, "p", 1, 1).await;
    assert!(!known);
    page.types(2, "b", true).await;
    assert_eq!(page.end().await, "typed 2");
    assert_eq!(rig.typed(), "\rb");
}

/// A call that nobody can say the end of is a gap, and there is no last word after one.
#[tokio::test]
async fn a_hub_that_ends_while_a_write_hangs_has_no_last_word() {
    let rig = rig().await;
    let (mut page, _) = Named::on(&rig, LEAD, "p", 0, 0).await;
    rig.mux.lock().unwrap().hangs = Some("pane.send_text");
    page.types(1, "a", false).await;
    until("it hangs", || rig.typed() == "a").await;
    let since = Instant::now();
    starts_again(&rig).await;
    assert!(since.elapsed() < Duration::from_secs(1), "it held the stop");
    assert_eq!(page.end().await, "1-1 may_have_arrived");
    assert_eq!(next_last(&mut page).await, None);
}

/// Up to where the last word says all is settled; `None` when the socket ends without it.
async fn next_last(page: &mut Named) -> Option<u64> {
    loop {
        let v = next(&mut page.socket).await;
        if v.is_null() || v["type"] == "last" {
            return v["n"].as_u64();
        }
    }
}

/// Every call that a view or a write makes.
const CALLS: [&str; 4] = [
    "agent.get",
    "pane.read",
    "pane.send_text",
    "pane.process_info",
];

/// #2879: a call that is slow and answers is no gap: what waited behind it goes in whole.
#[tokio::test]
async fn what_waits_behind_a_slow_answer_is_typed_once_and_in_order() {
    let rig = rig().await;
    let (mut page, _) = Named::on(&rig, LEAD, "p", 0, 0).await;
    let slow = Duration::from_millis(2_500);
    (rig.mux.lock().unwrap().late).insert("pane.send_text", slow);
    page.types(1, "a", false).await;
    until("the first is there", || rig.typed() == "a").await;
    for (n, text) in [(2, "b"), (3, "c"), (4, "\r"), (5, "d")] {
        page.types(n, text, false).await;
    }
    assert_eq!(page.end().await, "typed 1");
    rig.mux.lock().unwrap().late.clear();
    loop {
        let end = page.end().await;
        assert!(end.starts_with("typed"), "{end}");
        if end == "typed 5" {
            break;
        }
    }
    assert_eq!(rig.typed(), "abc\rd");
}

/// #2879: nor does it go into a question that came up while that answer was on its way, whether
/// the screen shows it or only herdr's late word.
#[tokio::test]
async fn what_waits_behind_a_slow_answer_is_not_typed_into_a_question() {
    for (screen, is_told) in [("Sure?\n❯ 1. Yes", false), ("Shall I? [y/N]", true)] {
        let rig = rig().await;
        let (mut page, _) = Named::on(&rig, LEAD, "p", 0, 0).await;
        let slow = Duration::from_millis(2_500);
        (rig.mux.lock().unwrap().late).insert("pane.send_text", slow);
        page.types(1, "a", false).await;
        until("the first is there", || rig.typed() == "a").await;
        page.types(2, "1", false).await;
        page.types(3, "\r", false).await;
        rig.mux.lock().unwrap().screen = screen.into();
        assert_eq!(page.end().await, "typed 1");
        if is_told {
            tokio::time::sleep(Duration::from_millis(100)).await;
            rig.mux.lock().unwrap().status = "blocked";
        }
        assert_eq!(page.end().await, "2-2 not_sent", "{screen}");
        assert_eq!(page.end().await, "3-3 not_sent", "{screen}");
        assert_eq!(rig.typed(), "a", "{screen}");
    }
}

/// #2879: herdr is back and slow, its word of the question comes later than the question, and the
/// screen's rules do not know it: one answer from before that word is no proof.
#[tokio::test]
async fn what_was_held_waits_for_the_late_word_of_a_slow_herdr_too() {
    let slow = Duration::from_millis(550);
    // Held for a moment, and for longer; and a look that began before the word and ends after it.
    for (held, calls) in [(200, &CALLS[..]), (500, &CALLS[..]), (500, &["pane.read"])] {
        let rig = rig().await;
        let (mut page, _) = Named::on(&rig, LEAD, "p", 0, 0).await;
        rig.away(true);
        page.types(1, "\r", false).await;
        tokio::time::sleep(Duration::from_millis(held)).await;
        {
            let mut mux = rig.mux.lock().unwrap();
            mux.screen = "Shall I? [y/N]".into();
            mux.late = calls.iter().map(|c| (*c, slow)).collect();
        }
        rig.away(false);
        tokio::time::sleep(Duration::from_millis(300)).await;
        rig.mux.lock().unwrap().status = "blocked";
        assert_eq!(page.end().await, "1-1 not_sent", "{held} ms, {calls:?}");
        assert_eq!(rig.typed(), "", "{held} ms, {calls:?}");
    }
}

/// #2879: each check has its own time, so a herdr that is slow at every call is typed into.
#[tokio::test]
async fn what_was_held_is_typed_when_every_check_is_slow_and_answered() {
    let rig = rig().await;
    let (mut page, _) = Named::on(&rig, LEAD, "p", 0, 0).await;
    rig.mux.lock().unwrap().late = CALLS.map(|c| (c, Duration::from_millis(600))).into();
    page.types(1, "\r", false).await;
    page.types(2, "\r", false).await;
    page.types(3, "b", false).await;
    for n in 1..=3 {
        assert_eq!(page.end().await, format!("typed {n}"));
    }
    assert_eq!(rig.typed(), "\r\rb");
}

/// #2879: herdr takes a key and is silent from there on, to the view's own checks too. It is named
/// on the view it was typed into, with what waits behind it.
#[tokio::test]
async fn a_herdr_that_never_answers_again_is_named_on_the_same_view() {
    let rig = rig().await;
    let (mut page, _) = Named::on(&rig, LEAD, "p", 0, 0).await;
    let since = Instant::now();
    page.types(1, "a", false).await;
    rig.mux.lock().unwrap().hangs = Some("pane.send_text");
    until("the key is there", || rig.typed() == "a").await;
    rig.mux.lock().unwrap().late = CALLS.map(|c| (c, Duration::from_secs(600))).into();
    page.types(2, "b", false).await;
    assert_eq!(page.end().await, "1-1 may_have_arrived");
    assert_eq!(page.end().await, "2-2 not_sent");
    let took = since.elapsed();
    assert!(took >= Duration::from_secs(3), "{took:?}");
    assert!(took < Duration::from_secs(6), "{took:?}");
    assert_eq!(rig.typed(), "a");
}

/// #2879: a call under way holds neither its page nor the view of a pane that closes.
#[tokio::test]
async fn a_page_or_a_pane_that_goes_while_a_write_hangs_is_gone_at_once() {
    let rig = rig().await;
    let (mut page, _) = Named::on(&rig, LEAD, "p", 0, 0).await;
    rig.mux.lock().unwrap().hangs = Some("pane.send_text");
    page.types(1, "a", false).await;
    until("it hangs", || rig.typed() == "a").await;
    let since = Instant::now();
    drop(page);
    let (mut page, known) = Named::on(&rig, LEAD, "p", 1, 0).await;
    assert!(known);
    rig.mux.lock().unwrap().closed = true;
    loop {
        let v = next(&mut page.socket).await;
        assert!(!v.is_null(), "the view ended without a word");
        if v["type"] == "gone" {
            assert_eq!(v["reason"], "the pane is closed");
            break;
        }
    }
    assert!(since.elapsed() < Duration::from_secs(3), "the write's time");
    assert_eq!(rig.typed(), "a");
}

/// #2879: a scroll is no write: one that is slow makes the look before it old.
#[tokio::test]
async fn a_slow_scroll_to_the_end_is_followed_by_a_new_look() {
    let rig = rig().await;
    let (mut page, _) = Named::on(&rig, LEAD, "p", 0, 0).await;
    {
        let mut mux = rig.mux.lock().unwrap();
        mux.scrolled.0 = 40;
        mux.hangs = Some("pane.scroll");
    }
    // Until the view knows of it a key goes in with no scroll.
    while said(&mut page.socket).await != json!({"type": "scrolled", "back": true}) {}
    page.types(1, "\r", false).await;
    until("it scrolls", || !rig.calls().is_empty()).await;
    rig.mux.lock().unwrap().screen = "Sure?\n❯ 1. Yes".into();
    tokio::time::sleep(Duration::from_millis(1_300)).await;
    rig.mux.lock().unwrap().hangs = None;
    assert_eq!(page.end().await, "1-1 not_sent");
    assert_eq!(rig.typed(), "");
}

/// An update in the middle of typing, again and again: whole, in order, once, and nothing named.
#[tokio::test]
async fn six_hundred_inputs_arrive_once_and_in_order_through_restarts_of_the_hub() {
    let rig = rig().await;
    let (mut page, _) = Named::on(&rig, LEAD, "p", 0, 0).await;
    let mut want = String::new();
    let mut open: Vec<(u64, String)> = Vec::new();
    for n in 1..=600_u64 {
        let text = match n % 7 {
            0 => "\r".to_string(),
            _ => format!("{n},"),
        };
        want += &text;
        page.types(n, &text, false).await;
        open.push((n, text));
        if n % 50 == 0 {
            // Every other time with herdr away: what is held was not sent.
            let is_away = n % 100 == 0;
            if is_away {
                rig.away(true);
            }
            starts_again(&rig).await;
            let settled = loop {
                let v = next(&mut page.socket).await;
                assert_ne!(v["type"], "refused", "{v}");
                assert!(!v.is_null(), "it ended with no last word");
                if v["type"] == "last" {
                    break v["n"].as_u64().unwrap();
                }
            };
            if is_away {
                rig.away(false);
            }
            open.retain(|(n, _)| *n > settled);
            let (next, known) = Named::on(&rig, LEAD, "p", settled, settled).await;
            assert!(!known);
            page = next;
            for (n, text) in &open {
                page.types(*n, text, true).await;
            }
        }
    }
    while page.end().await != "typed 600" {}
    assert_eq!(rig.typed(), want);
}

/// The whole road: the socket is cut again and again, herdr goes away in between, and the page
/// sends again what it has no answer for.
#[tokio::test]
async fn six_hundred_inputs_arrive_once_and_in_order_through_cuts_of_socket_and_herdr() {
    let rig = rig().await;
    let (mut page, _) = Named::on(&rig, LEAD, "p", 0, 0).await;
    let (mut want, mut ended) = (String::new(), 0_u64);
    let mut open: Vec<(u64, String)> = Vec::new();
    for n in 1..=600_u64 {
        match n % 100 {
            30 => rig.away(true),
            40 => rig.away(false),
            _ => {}
        }
        let text = match n % 7 {
            0 => "\r".to_string(),
            _ => format!("{n},"),
        };
        want += &text;
        page.types(n, &text, false).await;
        open.push((n, text));
        // Also while herdr is away, and right after it is back.
        if n % 35 == 0 {
            let (next, known) = Named::on(&rig, LEAD, "p", n, ended).await;
            assert!(known);
            page = next;
            for (n, text) in &open {
                page.types(*n, text, true).await;
            }
        }
        if n % 20 == 0 && !(30..40).contains(&(n % 100)) {
            while ended < n {
                let said = page.end().await;
                let up_to = said.strip_prefix("typed ").expect(&said);
                ended = ended.max(up_to.parse().unwrap());
            }
            open.retain(|(n, _)| *n > ended);
        }
    }
    assert_eq!(rig.typed(), want);
}
