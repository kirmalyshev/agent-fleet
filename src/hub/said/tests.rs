use std::sync::Arc;

use super::*;
use crate::event::{Actor, ActorKind, Envelope, SaidKept};
use crate::store::Store;

const A: &str = "agent:h/s/a";
const B: &str = "agent:other/s/b";

fn hub() -> Hub {
    Hub::new(Store::memory().unwrap()).unwrap()
}

fn say(h: &mut Hub, agent: &str, speaker: Speaker, text: &str) -> String {
    let actor = Actor {
        kind: ActorKind::Agent,
        id: agent.into(),
    };
    let body = Known::SaidKept(SaidKept {
        speaker,
        chars: 0,
        text: Some(text.into()),
    });
    let raw = serde_json::to_value(Envelope::new(actor, "p", body)).unwrap();
    h.submit_as(&raw, &Scope::Shared(Arc::default()))
        .unwrap()
        .id
}

fn texts(h: &Hub, which: store::Said) -> Vec<Option<String>> {
    let found = h.store.said(&which, MOST).unwrap();
    found.into_iter().map(|(_, text)| text).collect()
}

#[test]
fn the_log_holds_no_text_and_the_table_holds_it_masked_and_cut() {
    let mut h = hub();
    say(&mut h, A, Speaker::Person, "use password=hunter2 there");
    say(&mut h, A, Speaker::Agent, &"é".repeat(REPLY_KEPT));
    for e in h.store.after(None, 10).unwrap() {
        let json = serde_json::to_string(&e).unwrap();
        assert!(
            !json.contains("\"text\"") && !json.contains("hunter2"),
            "{json}"
        );
    }
    let kept = texts(&h, store::Said::default());
    assert_eq!(kept[0].as_deref(), Some("use password=[masked] there"));
    let reply = kept[1].as_deref().unwrap();
    assert!(reply.ends_with('…') && reply.len() <= REPLY_KEPT + '…'.len_utf8());
}

#[test]
fn forgetting_takes_one_record_a_day_or_an_agent_and_leaves_the_event() {
    let mut h = hub();
    let first = say(&mut h, A, Speaker::Person, "one");
    say(&mut h, A, Speaker::Agent, "two");
    say(&mut h, B, Speaker::Person, "three");
    let by_id = store::Said {
        id: Some(first),
        ..Default::default()
    };
    assert_eq!(h.store.forget_said(&by_id).unwrap().len(), 1);
    let of_a = store::Said {
        agent: Some(A.into()),
        ..Default::default()
    };
    assert_eq!(h.store.forget_said(&of_a).unwrap().len(), 1);
    assert_eq!(
        texts(&h, store::Said::default()),
        [None, None, Some("three".into())]
    );
    let today = store::Said {
        day: Some(chrono::Utc::now().format("%Y-%m-%d").to_string()),
        ..Default::default()
    };
    assert_eq!(h.store.forget_said(&today).unwrap().len(), 1);
    assert_eq!(h.store.after(None, 10).unwrap().len(), 3);
}

#[test]
fn a_posted_text_is_cut_and_masked_before_the_lock() {
    let long = format!("password=hunter2 {}", "é".repeat(3 * PROMPT_KEPT));
    let mut raw = serde_json::json!({
        "type": "said.kept",
        "data": { "speaker": "person", "chars": 0, "text": long },
    });
    prepare(&mut raw);
    let once = raw["data"]["text"].as_str().unwrap().to_string();
    assert!(once.starts_with("password=[masked] "), "{}", &once[..40]);
    assert!(once.ends_with('…') && once.len() <= PROMPT_KEPT + '…'.len_utf8());
    prepare(&mut raw);
    assert_eq!(raw["data"]["text"].as_str(), Some(once.as_str()));
    let mut other = serde_json::json!({ "type": "msg.sent", "data": { "text": "password=x" } });
    prepare(&mut other);
    assert_eq!(other["data"]["text"], "password=x");
}

#[test]
fn the_log_and_the_files_beside_it_are_their_owners_alone() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("hub.db");
    std::fs::write(&db, "").unwrap();
    std::fs::set_permissions(&db, std::fs::Permissions::from_mode(0o644)).unwrap();
    let store = Store::open(&db).unwrap();
    let mut h = Hub::new(store).unwrap();
    say(&mut h, A, Speaker::Person, "hello");
    for name in ["hub.db", "hub.db-wal"] {
        let mode = std::fs::metadata(dir.path().join(name)).unwrap();
        assert_eq!(mode.permissions().mode() & 0o777, 0o600, "{name}");
    }
}

#[test]
fn a_reader_in_the_way_of_the_write_ahead_file_is_said() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("hub.db");
    let mut h = Hub::new(Store::open(&db).unwrap()).unwrap();
    say(&mut h, A, Speaker::Person, "one");
    let reader = rusqlite::Connection::open(&db).unwrap();
    reader.execute_batch("BEGIN").unwrap();
    reader
        .query_row("SELECT COUNT(*) FROM said", [], |_| Ok(()))
        .unwrap();
    say(&mut h, A, Speaker::Person, "two");
    let all = store::Said {
        agent: Some(A.into()),
        ..Default::default()
    };
    assert_eq!(h.store.forget_said(&all).unwrap().len(), 2);
    assert!(!h.store.clear_wal().unwrap());
    reader.execute_batch("COMMIT").unwrap();
    assert!(h.store.clear_wal().unwrap());
}

#[test]
fn a_hosts_token_reads_only_an_agent_of_that_host() {
    let host = Scope::Host("h".into());
    assert!(may_read(&host, Some(A)).is_ok());
    assert!(may_read(&host, Some(B)).is_err());
    assert!(may_read(&host, None).is_err());
    assert!(may_read(&Scope::Shared(Arc::default()), None).is_ok());
}

#[tokio::test]
async fn a_hosts_token_over_http_reads_one_agent_of_its_host_and_forgets_nothing() {
    let mut h = hub();
    say(&mut h, A, Speaker::Person, "mine");
    say(&mut h, B, Speaker::Person, "theirs");
    let mut tokens = crate::hub::Tokens::new("operator".into());
    tokens.scoped.push(("of-h".into(), Scope::Host("h".into())));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let app = crate::hub::router_shared(Arc::new(std::sync::Mutex::new(h)), tokens);
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let http = reqwest::Client::new();
    let read = |agent: &str| {
        let asked = http.get(format!("{base}/said{agent}")).bearer_auth("of-h");
        async move {
            let got = asked.send().await.unwrap();
            (got.status().as_u16(), got.text().await.unwrap())
        }
    };
    let (status, body) = read(&format!("?agent={A}")).await;
    assert_eq!(status, 200);
    assert!(body.contains("mine") && !body.contains("theirs"), "{body}");
    for other in [format!("?agent={B}"), String::new()] {
        let (status, body) = read(&other).await;
        assert_eq!(status, 403, "{other}");
        assert!(!body.contains("mine") && !body.contains("theirs"), "{body}");
    }
    let forget = http.post(format!("{base}/said/forget")).bearer_auth("of-h");
    let got = forget.json(&serde_json::json!({ "agent": A })).send();
    assert_eq!(got.await.unwrap().status().as_u16(), 403);
}
