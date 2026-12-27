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
    assert_eq!(h.store.forget_said(&by_id).unwrap(), 1);
    let of_a = store::Said {
        agent: Some(A.into()),
        ..Default::default()
    };
    assert_eq!(h.store.forget_said(&of_a).unwrap(), 1);
    assert_eq!(
        texts(&h, store::Said::default()),
        [None, None, Some("three".into())]
    );
    let today = store::Said {
        day: Some(chrono::Utc::now().format("%Y-%m-%d").to_string()),
        ..Default::default()
    };
    assert_eq!(h.store.forget_said(&today).unwrap(), 1);
    assert_eq!(h.store.after(None, 10).unwrap().len(), 3);
}

#[test]
fn a_hosts_token_reads_only_an_agent_of_that_host() {
    let host = Scope::Host("h".into());
    assert!(may_read(&host, Some(A)).is_ok());
    assert!(may_read(&host, Some(B)).is_err());
    assert!(may_read(&host, None).is_err());
    assert!(may_read(&Scope::Shared(Arc::default()), None).is_ok());
}
