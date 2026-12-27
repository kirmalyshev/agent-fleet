//! Two hubs in one test (#2570): one dials the other, and a tell goes over and comes back.

use std::path::Path;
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

    peers::remove(a.dir.path(), "b").unwrap();
    for _ in 0..200 {
        if !a.hub.lock().unwrap().peers.links.contains_key("b") {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let (status, said) = a.tell(LEAD, "peer:b/boss", "ASK").await;
    assert_eq!(status, 409, "{said}");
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
        }),
    );
    let id = ask.id.clone();
    let since = ask.ts;
    hub.append(ask.into_event()).unwrap();
    hub.peer_remind(&[], since + chrono::Duration::hours(3));
    assert!(!hub.state.peer_tells[&id].reminded);
    hub.peer_remind(&[], since + chrono::Duration::hours(4));
    assert!(hub.state.peer_tells[&id].reminded);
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
fn a_name_from_the_other_hub_holds_no_control_character() {
    assert!(is_name("s-12"));
    for bad in [
        "a\u{1b}[2J",
        "a\u{7}",
        "a\u{0}b",
        "a\u{9b}",
        "a b",
        "a/b",
        "",
    ] {
        assert!(!is_name(bad), "{bad:?}");
    }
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
fn a_dial_that_keeps_failing_the_same_way_is_said_once() {
    let mut peers = Peers::default();
    assert!(peers.dial_failed("b", "refused"));
    assert!(!peers.dial_failed("b", "refused"));
    assert!(peers.dial_failed("b", "timed out"));
    peers.failing.remove("b");
    assert!(peers.dial_failed("b", "timed out"), "after the link was up");
}
