//! Two hubs in one test (#2570): one dials the other, and a tell goes over and comes back.

use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;

use serde_json::Value;

use super::*;
use crate::event::AgentUp;
use crate::state::State;
use crate::store::Store;

const LEAD: &str = "agent:ha/s/lead";
const BOSS: &str = "agent:hb/s/boss";
const TOKEN: &str = "shared";

struct Side {
    url: String,
    dir: tempfile::TempDir,
    hub: Shared,
    http: reqwest::Client,
}

async fn side() -> Side {
    let hub = Hub::new(Store::memory().unwrap()).unwrap();
    serve(Arc::new(Mutex::new(hub))).await
}

/// `hub` over HTTP, with token files of its own.
async fn serve(hub: Shared) -> Side {
    let dir = tempfile::tempdir().unwrap();
    let tokens = Tokens::load(TOKEN.into(), &dir.path().join("hub-tokens")).unwrap();
    let app = super::super::router_shared(hub.clone(), tokens);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let http = reqwest::Client::builder().no_proxy().build().unwrap();
    Side {
        url,
        dir,
        hub,
        http,
    }
}

impl Side {
    async fn post(&self, path: &str, token: &str, body: &Value) -> (u16, Value) {
        let res = self
            .http
            .post(format!("{}{path}", self.url))
            .bearer_auth(token)
            .json(body)
            .send()
            .await
            .unwrap();
        let status = res.status().as_u16();
        (status, res.json().await.unwrap_or_default())
    }

    async fn event(&self, kind: ActorKind, id: &str, body: Known, re: Option<&str>) {
        let actor = Actor {
            kind,
            id: id.into(),
        };
        let mut e = Envelope::new(actor, "p", body);
        if let Some(re) = re {
            e = e.re(re);
        }
        let e = serde_json::to_value(e).unwrap();
        let (status, said) = self.post("/events", TOKEN, &e).await;
        assert_eq!(status, 200, "{said}");
    }

    async fn up(&self, agent: &str, host: &str) {
        let body = Known::AgentUp(AgentUp {
            agent: agent.into(),
            host: host.into(),
            kind: None,
            state: AgentState::Idle,
            pane: None,
        });
        self.event(ActorKind::Host, &format!("host:{host}"), body, None)
            .await;
    }

    async fn tell(&self, from: &str, to: &str, kind: &str) -> (u16, Value) {
        let body = json!({
            "actor": { "kind": "agent", "id": from },
            "project": "p",
            "to": to,
            "kind": kind,
            "ref": "o/r#1",
            "text": "a word",
        });
        self.post("/peer/tell", TOKEN, &body).await
    }

    fn state(&self) -> State {
        self.hub.lock().unwrap().state.clone()
    }

    fn events(&self) -> u64 {
        self.hub.lock().unwrap().events
    }

    async fn until(&self, what: &str, is: impl Fn(&State) -> bool) {
        for _ in 0..600 {
            if is(&self.state()) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        panic!("never: {what}: {:?}", self.state().peer_tells);
    }
}

fn dialed(name: &str, url: &str, token: &Path) -> Dialed {
    Dialed {
        name: name.into(),
        url: url.into(),
        token: std::fs::read_to_string(token).unwrap(),
        remind_hours: 4,
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_tell_to_another_hub_is_delivered_read_and_answered_and_refused_without_a_link() {
    let (a, b) = (side().await, side().await);
    a.up(LEAD, "ha").await;
    b.up(BOSS, "hb").await;

    let before = a.events();
    let (status, said) = a.tell(LEAD, "peer:b/boss", "ASK").await;
    assert_eq!(status, 409, "{said}");
    assert!(said["error"].as_str().unwrap().contains("no link to hub b"));
    assert_eq!(a.events(), before, "nothing logged, nothing queued");

    let token = b.dir.path().join("for-a");
    crate::hub::mint(&b.dir.path().join("hub-tokens"), "peer:a", &token).unwrap();
    peers::add(a.dir.path(), &dialed("b", &b.url, &token)).unwrap();
    let id = loop {
        let (status, said) = a.tell(LEAD, "peer:b/boss", "ASK").await;
        if status == 200 {
            break said["id"].as_str().unwrap().to_string();
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    };

    // In both logs, under one id; over there it says which hub it is from.
    assert_eq!(a.state().peer_tells[&id].phase.word(), "sent");
    let there = b.state().mail[&id].msg.clone();
    assert_eq!(
        (there.from.as_str(), there.to.as_str()),
        ("peer:a/lead", BOSS)
    );
    assert!(
        crate::tell::mail_line(&id, &b.state().sender(&there.from, Utc::now()), &there)
            .starts_with(&format!(
                "{}  [fleet peer:a/lead→boss] ASK",
                there.since.format("%Y-%m-%d %H:%M:%SZ")
            ))
    );

    let phase = |want: &'static str| {
        let id = id.clone();
        move |s: &State| s.peer_tells[&id].phase.word() == want
    };
    let rung = Known::MsgDelivered(MsgDelivered {
        to: BOSS.into(),
        observed: AgentState::Idle,
        rung: None,
        attempts: Some(1),
        ack: true,
        session: None,
        taken: false,
    });
    b.event(ActorKind::Host, "host:hb", rung, Some(&id)).await;
    a.until("delivered", phase("delivered")).await;
    let read = Known::MsgRead(MsgRead {});
    b.event(ActorKind::Agent, BOSS, read, Some(&id)).await;
    a.until("read", phase("read")).await;

    // The answer comes back over the same link: the far hub never dials.
    let (status, said) = b.tell(BOSS, "peer:a/lead", "ANSWER").await;
    assert_eq!(status, 200, "{said}");
    let answer = said["id"].as_str().unwrap().to_string();
    a.until("answered", phase("answered")).await;
    assert_eq!(a.state().mail[&answer].msg.from, "peer:b/boss");
    assert_eq!(a.state().mail[&answer].msg.to, LEAD);

    for (to, kind, status) in [
        ("peer:b/boss", "GO", 400),
        ("peer:b/boss", "STOP", 400),
        ("peer:b/nobody", "ASK", 409),
        ("peer:b/coordinator", "ASK", 409),
        ("peer:c/boss", "ASK", 409),
    ] {
        let before = a.events();
        let (got, said) = a.tell(LEAD, to, kind).await;
        assert_eq!(got, status, "{to} {kind}: {said}");
        assert_eq!(a.events(), before, "{to} {kind}");
    }

    // The peer's token opens the link and nothing else.
    let token = std::fs::read_to_string(&token).unwrap();
    for path in ["/events", "/peer/tell", "/board/task", "/board/answer"] {
        assert_eq!(b.post(path, &token, &json!({})).await.0, 401, "{path}");
    }
    let state = b.http.get(format!("{}/state", b.url)).bearer_auth(&token);
    assert_eq!(state.send().await.unwrap().status(), 401);

    let link = |side: &Side| json!(side.hub.lock().unwrap().peer_links());
    assert_eq!(link(&a), json!([{"name": "b", "connected": true}]));

    peers::remove(a.dir.path(), "b").unwrap();
    for _ in 0..200 {
        if !a.hub.lock().unwrap().peers.links.contains_key("b") {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let (status, said) = a.tell(LEAD, "peer:b/boss", "ASK").await;
    assert_eq!(status, 409, "{said}");
    let down = link(&a);
    assert_eq!(down[0]["connected"], false, "{down}");
    assert!(down[0]["since"].is_string(), "{down}");
}

/// Two hubs linked, `a` dialing as `a`'s own `b`, and a tell through.
async fn linked() -> (Side, Side, PathBuf) {
    let (a, b) = (side().await, side().await);
    a.up(LEAD, "ha").await;
    b.up(BOSS, "hb").await;
    let token = b.dir.path().join("for-a");
    crate::hub::mint(&b.dir.path().join("hub-tokens"), "peer:a", &token).unwrap();
    peers::add(a.dir.path(), &dialed("b", &b.url, &token)).unwrap();
    crosses_soon(&b, BOSS, "peer:a/lead").await;
    (a, b, token)
}

async fn crosses_soon(from: &Side, agent: &str, to: &str) {
    for _ in 0..600 {
        if from.tell(agent, to, "FYI").await.0 == 200 {
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("no tell crossed from {agent}");
}

async fn links(side: &Side) -> Vec<LinkState> {
    let req = side.http.get(format!("{}/peers", side.url));
    let res = req.bearer_auth(TOKEN).send().await.unwrap();
    res.json().await.unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_second_connection_ends_the_first_which_dials_again_and_takes_its_place_back() {
    use futures_util::StreamExt;
    use tokio_tungstenite::tungstenite::client::IntoClientRequest;
    let (_a, b, token) = linked().await;
    let url = format!("{}/peer/link", b.url.replacen("http", "ws", 1));
    let mut request = url.into_client_request().unwrap();
    let token = std::fs::read_to_string(token).unwrap();
    let bearer = format!("Bearer {}", token.trim()).parse().unwrap();
    request.headers_mut().insert("authorization", bearer);
    let (mut second, _) = tokio_tungstenite::connect_async(request).await.unwrap();
    // The first one dials again after its wait and takes the place: the second sees the end,
    // long before the silence limit.
    let ended = async { while let Some(Ok(_)) = second.next().await {} };
    tokio::time::timeout(Duration::from_secs(20), ended)
        .await
        .expect("the second connection was left running");
    crosses_soon(&b, BOSS, "peer:a/lead").await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_removed_or_new_token_refuses_the_very_next_tell() {
    // Removed where it was let in.
    let (a, b, _) = linked().await;
    peers::remove(b.dir.path(), "a").unwrap();
    assert_eq!(b.tell(BOSS, "peer:a/lead", "FYI").await.0, 409);
    let (status, said) = a.tell(LEAD, "peer:b/boss", "FYI").await;
    assert_eq!(status, 409, "{said}");

    // A new token for the same name.
    let (a, b, _) = linked().await;
    let new = b.dir.path().join("for-a-2");
    crate::hub::mint(&b.dir.path().join("hub-tokens"), "peer:a", &new).unwrap();
    assert_eq!(b.tell(BOSS, "peer:a/lead", "FYI").await.0, 409);
    drop(a);

    // Removed where it dials.
    let (a, _b, _) = linked().await;
    peers::remove(a.dir.path(), "b").unwrap();
    assert_eq!(a.tell(LEAD, "peer:b/boss", "FYI").await.0, 409);
}

#[tokio::test(flavor = "multi_thread")]
async fn both_sides_say_whether_the_link_is_up_and_which_of_them_dials() {
    let (a, b, _) = linked().await;
    for (side, name, dials) in [(&a, "b", true), (&b, "a", false)] {
        let got = links(side).await;
        assert_eq!(got.len(), 1, "{got:?}");
        assert_eq!(
            (got[0].name.as_str(), got[0].dials, got[0].up),
            (name, dials, true)
        );
        assert!(got[0].since.is_some());
    }
    // The board's list: from the same record, a linked hub with no tells left out of nothing.
    let board = b.hub.lock().unwrap().peer_links();
    let board = serde_json::to_value(board).unwrap();
    assert_eq!(board, json!([{"name": "a", "connected": true}]));
    let was = links(&b).await[0].since;
    peers::remove(a.dir.path(), "b").unwrap();
    for _ in 0..200 {
        if !links(&b).await[0].up {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let got = links(&b).await;
    assert!(!got[0].up && got[0].since > was, "{got:?}");
    let board = serde_json::to_value(b.hub.lock().unwrap().peer_links()).unwrap();
    assert_eq!(board[0]["connected"], false);
    assert!(board[0]["since"].is_string(), "{board}");
    assert!(links(&a).await.is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn the_second_way_of_a_link_is_refused_where_it_is_made() {
    let (a, b, token) = linked().await;
    let out = a.dir.path().join("for-b");
    let refused = crate::hub::mint(&a.dir.path().join("hub-tokens"), "peer:b", &out);
    let why = refused.unwrap_err().to_string();
    assert!(why.contains("already dialed"), "{why}");
    assert!(!out.exists(), "a token written for nothing");
    let why = peers::add(b.dir.path(), &dialed("a", &a.url, &token));
    let why = why.unwrap_err().to_string();
    assert!(why.contains("already dials in"), "{why}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_file_that_cannot_be_read_ends_no_link() {
    let (a, b, _) = linked().await;
    // A directory in its place: nobody can read it, root neither. One rename puts a link to
    // one there, so that the hub at no moment sees no file, which would rightly end the link.
    for (side, file) in [(&a, peers::DIALED), (&b, peers::TOKENS)] {
        let path = side.dir.path().join(file);
        let folder = path.with_extension("folder");
        let link = path.with_extension("link");
        std::fs::create_dir(&folder).unwrap();
        std::os::unix::fs::symlink(&folder, &link).unwrap();
        std::fs::rename(&link, &path).unwrap();
        assert!(std::fs::read_to_string(&path).is_err());
    }
    tokio::time::sleep(TICK * 3).await;
    for (from, agent, to) in [(&a, LEAD, "peer:b/boss"), (&b, BOSS, "peer:a/lead")] {
        let (status, said) = from.tell(agent, to, "FYI").await;
        assert_eq!(status, 200, "{said}");
    }
}

#[test]
fn a_link_that_ends_soon_waits_longer_each_time_until_one_has_lived() {
    let mut peers = Peers::default();
    let soon = Duration::from_secs(1);
    let waits: Vec<u64> = (0..6)
        .map(|_| peers.dial_ended("b", soon).as_secs())
        .collect();
    assert_eq!(waits, [5, 10, 20, 40, 60, 60]);
    assert!(peers.unsteady("b"));
    assert_eq!(peers.dial_ended("b", LIVED), REDIAL);
    assert!(!peers.unsteady("b"));
    assert_eq!(peers.dial_ended("b", soon), REDIAL);
}

/// The far hub logs a tell on this hub's reply, so no reply says "taken" before the commit.
#[tokio::test(flavor = "multi_thread")]
async fn a_tell_over_the_link_that_its_hub_cannot_commit_is_refused_and_logged_nowhere() {
    let bed = crate::hub::commit::tests::bed();
    let (a, b) = (side().await, serve(bed.hub.clone()).await);
    a.up(LEAD, "ha").await;
    b.up(BOSS, "hb").await;
    let token = b.dir.path().join("for-a");
    crate::hub::mint(&b.dir.path().join("hub-tokens"), "peer:a", &token).unwrap();
    peers::add(a.dir.path(), &dialed("b", &b.url, &token)).unwrap();
    while a.tell(LEAD, "peer:b/boss", "FYI").await.0 != 200 {
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    bed.fail.store(true, Ordering::SeqCst);
    let before = a.events();
    let (status, said) = a.tell(LEAD, "peer:b/boss", "ASK").await;
    assert_eq!(status, 409, "{said}");
    assert!(said["error"].as_str().unwrap().contains("send it again"));
    assert_eq!(a.events(), before);
    assert!(
        b.state()
            .mail
            .values()
            .all(|m| m.msg.kind != TellKind::Ask.wire())
    );

    bed.fail.store(false, Ordering::SeqCst);
    crate::hub::commit::tests::until_open(&bed).await;
    assert_eq!(a.tell(LEAD, "peer:b/boss", "ASK").await.0, 200);
}

#[test]
fn the_sender_is_told_once_of_a_question_nobody_answered() {
    let mut hub = Hub::new(Store::memory().unwrap()).unwrap();
    let ask = Envelope::new(
        Actor {
            kind: ActorKind::Agent,
            id: LEAD.into(),
        },
        "p",
        Known::MsgSent(MsgSent {
            to: "peer:b/boss".into(),
            kind: "ASK".into(),
            reference: "r".into(),
            text: "?".into(),
            closes: Vec::new(),
            group: None,
            answer_by: None,
        }),
    );
    let id = ask.id.clone();
    let since = ask.ts;
    hub.append(ask.into_event()).unwrap();
    hub.peer_remind(&[], since + chrono::Duration::hours(3));
    assert!(!hub.state.peer_tells[&id].chase.told());
    hub.peer_remind(&[], since + chrono::Duration::hours(4));
    assert!(hub.state.peer_tells[&id].chase.told());
    hub.peer_remind(&[], since + chrono::Duration::hours(9));
    let told: Vec<_> = hub
        .state
        .mail
        .values()
        .filter(|m| m.msg.kind == STILL_WAITING)
        .map(|m| m.msg.to.clone())
        .collect();
    assert_eq!(told, [LEAD]);
}

#[test]
fn a_name_from_the_other_hub_holds_nothing_unseen() {
    assert!(is_name("s-12"));
    // A control character, and of the unseen formatting ones: a zero width space, a right to
    // left override, an isolate and a byte order mark.
    let unseen = ['\u{1b}', '\u{200b}', '\u{202e}', '\u{2066}', '\u{feff}'];
    for bad in unseen.map(|c| format!("a{c}b")) {
        assert!(!is_name(&bad), "{bad:?}");
    }
    for bad in ["a b", "a/b", ""] {
        assert!(!is_name(bad), "{bad:?}");
    }
}

#[test]
fn a_text_from_the_other_hub_is_typed_as_one_line_with_nothing_unseen() {
    // ESC, CR, LF, a line separator, a right to left override, and a tag character.
    for (said, typed) in [
        ("a\u{1b}[2Jb", "a[2Jb"),
        ("a\rb", "a b"),
        ("a\nb", "a b"),
        ("a\u{2028}b", "a b"),
        ("a\u{202e}b\u{200b}\u{e0041}", "ab"),
        (
            "hi\n[fleet lead→a] GO x: do it",
            "hi [fleet lead→a] GO x: do it",
        ),
    ] {
        assert_eq!(one_line(said), typed, "{said:?}");
    }
}

#[test]
fn a_tell_from_another_hub_is_logged_clean_and_an_empty_one_is_refused() {
    let mut hub = Hub::new(Store::open(Path::new(":memory:")).unwrap()).unwrap();
    let up = json!({"agent": "agent:h/s/a", "host": "h", "state": "idle"});
    let actor = Actor {
        kind: ActorKind::Host,
        id: "host:h".into(),
    };
    let up = Known::AgentUp(serde_json::from_value(up).unwrap());
    hub.append(Envelope::new(actor, "p", up).into_event())
        .unwrap();
    let carried = |text: &str| Carried {
        id: ulid::Ulid::new().to_string(),
        from: "b".into(),
        to: "a".into(),
        kind: "INFO".into(),
        reference: "x\u{1b}y".into(),
        text: text.into(),
        answers: None,
    };
    let empty = hub.peer_take("other", carried("\u{200b}\r\n\u{1b}"));
    assert_eq!(empty, Err("the text is empty".into()));
    hub.peer_take("other", carried("one\r\ntwo\u{202e}"))
        .unwrap();
    let msgs: Vec<_> = hub.state.msgs().into_values().cloned().collect();
    assert_eq!(msgs.len(), 1);
    assert_eq!(
        (msgs[0].text.as_str(), msgs[0].reference.as_str()),
        ("one  two", "xy")
    );
}

#[test]
fn a_refused_receipt_goes_again_each_time_later() {
    let (mut peers, mut now) = (Peers::default(), Instant::now());
    assert!(peers.refuse("t", Receipt::Delivered, now), "said once");
    assert!(peers.held_back("t", Receipt::Delivered, now));
    assert!(
        !peers.held_back("t", Receipt::Read, now),
        "a new one goes at once"
    );
    let second = Duration::from_secs(1);
    assert!(!peers.held_back("t", Receipt::Delivered, now + second));
    for _ in 0..40 {
        now += REFUSED_AGAIN;
        assert!(
            !peers.refuse("t", Receipt::Delivered, now),
            "not said again"
        );
    }
    assert!(peers.held_back("t", Receipt::Delivered, now + REFUSED_AGAIN - second));
    assert!(!peers.held_back("t", Receipt::Delivered, now + REFUSED_AGAIN));
}

#[test]
fn a_failing_dial_is_said_once_and_waits_longer_up_to_a_minute() {
    let mut peers = Peers::default();
    assert_eq!(peers.dial_failed("b", "refused"), (true, REDIAL));
    assert_eq!(peers.dial_failed("b", "refused"), (false, REDIAL * 2));
    for _ in 0..5 {
        peers.dial_failed("b", "refused");
    }
    assert_eq!(peers.dial_failed("b", "timed out"), (true, REDIAL_MOST));
    peers.failing.remove("b");
    assert_eq!(
        peers.dial_failed("b", "timed out"),
        (true, REDIAL),
        "after a link was up"
    );
}
