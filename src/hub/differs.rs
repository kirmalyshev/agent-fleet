//! `POST /board/differs` (#3117): a board page found that its board, put together from the changes
//! of `/board?since=`, is not the hub's, and names the entries. The hub writes a line to its log and
//! tells the coordinator, as the hub: nothing a page sends reads as the operator's words.

use std::time::{Duration, Instant};

use axum::Json;
use axum::body::Bytes;
use axum::extract::rejection::BytesRejection;
use axum::extract::{DefaultBodyLimit, Extension, State as AxState};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{MethodRouter, post};
use chrono::Utc;
use serde::Deserialize;
use serde_json::json;

use super::{Hub, PAGE_NAME, Scope, Shared, error, operator_only, reject};
use crate::event::{Actor, ActorKind, Envelope, Known, MsgSent};

/// What the page sends at most, 21 names of 120 characters, fits also when each is escaped.
const MOST_BYTES: usize = 32 * 1024;
const MOST_NAMES: usize = 20;
const MOST_CHARS: usize = 120;
const LOG_EVERY: Duration = Duration::from_secs(60);
/// The project of the tell: a page belongs to none.
const PROJECT: &str = "fleet";

/// What this hub process said already.
#[derive(Default)]
pub(super) struct Said {
    /// Whether the coordinator was told: of a page from before this hub, and of the one it serves.
    /// Not by the name a request gives: a sender could make one tell after another.
    told: [bool; 2],
    logged: Option<Instant>,
}

impl Said {
    fn may_log(&mut self, now: Instant) -> bool {
        let is_due = self
            .logged
            .is_none_or(|at| now.saturating_duration_since(at) >= LOG_EVERY);
        if is_due {
            self.logged = Some(now);
        }
        is_due
    }
}

#[derive(Deserialize)]
struct Differs {
    /// The page's own name, as the hub wrote it into the page.
    #[serde(default)]
    page: String,
    names: Vec<String>,
}

pub(super) fn route() -> MethodRouter<Shared> {
    post(post_differs).layer(DefaultBodyLimit::max(MOST_BYTES))
}

async fn post_differs(
    AxState(hub): AxState<Shared>,
    Extension(scope): Extension<Scope>,
    body: Result<Bytes, BytesRejection>,
) -> Response {
    if let Err(r) = operator_only(&scope) {
        return reject(r);
    }
    let sent = body
        .ok()
        .and_then(|b| serde_json::from_slice::<Differs>(&b).ok());
    let Some((sent, names)) = sent.and_then(|s| named(&s.names).map(|names| (s, names))) else {
        return error(
            StatusCode::BAD_REQUEST,
            "expected {page, names}, with a name",
        );
    };
    hub.lock()
        .unwrap()
        .board_differs(sent.page == *PAGE_NAME, &names, Instant::now());
    Json(json!({ "now": Utc::now() })).into_response()
}

/// The names as they may stand in a log and in an agent's context: few, short, and of the
/// characters of ids only.
fn named(names: &[String]) -> Option<String> {
    let mut kept = names.iter().filter(|name| !name.is_empty());
    let first: Vec<String> = kept
        .by_ref()
        .take(MOST_NAMES)
        .map(|name| name.chars().take(MOST_CHARS).map(id_char).collect())
        .collect();
    let more = if kept.next().is_some() {
        " and more"
    } else {
        ""
    };
    (!first.is_empty()).then(|| format!("{}{more}", first.join(", ")))
}

fn id_char(c: char) -> char {
    if c.is_ascii_alphanumeric() || "-_./:#".contains(c) {
        c
    } else {
        '_'
    }
}

impl Hub {
    fn board_differs(&mut self, is_served: bool, names: &str, now: Instant) {
        let page = if is_served {
            format!("the page this hub serves ({})", *PAGE_NAME)
        } else {
            "a page this hub does not serve now".to_string()
        };
        if self.differs.may_log(now) {
            eprintln!(
                "agent-fleet hub: a board put together from changes was not the hub's, on {page}: {names}"
            );
        }
        if self.differs.told[usize::from(is_served)] {
            return;
        }
        let actor = Actor {
            kind: ActorKind::Hub,
            id: "hub".into(),
        };
        let tell = Known::MsgSent(MsgSent {
            to: "coordinator".into(),
            kind: "FYI".into(),
            reference: "board-page".into(),
            text: format!(
                "a fault of agent-fleet's board page: the board it put together from the hub's changes was not the hub's. The person's work is not touched, and the page goes on with whole boards. It was {page}. The entries that differed, names only: {names}. Report it as an issue of agent-fleet, which is public: leave private names out. This is told once for this page; the hub's log has later ones."
            ),
            closes: Vec::new(),
            group: None,
            answer_by: None,
        });
        match self.append(Envelope::new(actor, PROJECT, tell).into_event()) {
            Ok(_) => self.differs.told[usize::from(is_served)] = true,
            Err(why) => self.complain(format_args!(
                "cannot tell the coordinator of the board page's fault: {why:?}"
            )),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;
    use std::sync::{Arc, Mutex};

    use serde_json::Value;

    use super::super::tests::kept_board_server;
    use super::super::{Tokens, router_shared};
    use super::*;
    use crate::store::Store;

    /// Who sent each tell of the board page, to whom, and its text.
    fn tells(hub: &Shared) -> Vec<(String, String, String)> {
        let state = serde_json::to_value(&hub.lock().unwrap().state).unwrap();
        let mail = state["mail"].as_object().unwrap().values();
        let text = |m: &Value, key: &str| m[key].as_str().unwrap().to_string();
        mail.map(|m| (text(m, "from"), text(m, "to"), text(m, "text")))
            .collect()
    }

    async fn send(base: &str, token: &str, body: String) -> u16 {
        reqwest::Client::new()
            .post(format!("{base}/board/differs"))
            .bearer_auth(token)
            .body(body)
            .send()
            .await
            .unwrap()
            .status()
            .as_u16()
    }

    #[tokio::test]
    async fn the_hub_tells_the_coordinator_once_for_its_page_and_once_for_others() {
        let (hub, base) = kept_board_server().await;
        let of =
            |page: &str| json!({ "page": page, "names": ["state/tasks/task:p/1"] }).to_string();
        for _ in 0..3 {
            assert_eq!(send(&base, "tok", of(&PAGE_NAME)).await, 200);
        }
        let told = tells(&hub);
        assert_eq!(told.len(), 1, "{told:?}");
        let (from, to, text) = &told[0];
        assert_eq!((from.as_str(), to.as_str()), ("hub", "coordinator"));
        for part in [
            "a fault of agent-fleet's board page",
            "work is not touched",
            "goes on with whole boards",
            "state/tasks/task:p/1",
            "Report it as an issue",
            PAGE_NAME.as_str(),
        ] {
            assert!(text.contains(part), "{part}: {text}");
        }
        // Whatever names a sender makes up, they are one page more and never a new one.
        for page in ["old", "older", "made up"] {
            assert_eq!(send(&base, "tok", of(page)).await, 200);
        }
        let told = tells(&hub);
        assert_eq!(told.len(), 2, "{told:?}");
        assert!(told.iter().all(|(.., text)| !text.contains("made up")));
    }

    #[tokio::test]
    async fn what_is_no_list_of_names_is_a_400_and_tells_nobody() {
        let (hub, base) = kept_board_server().await;
        let long = json!({ "names": ["x".repeat(MOST_BYTES)] }).to_string();
        for body in [
            "",
            "{}",
            "[]",
            r#"{"names":[]}"#,
            r#"{"names":[""]}"#,
            r#"{"names":[1]}"#,
            &long,
        ] {
            assert_eq!(send(&base, "tok", body.into()).await, 400, "{:.40}", body);
        }
        assert_eq!(send(&base, "other", r#"{"names":["a"]}"#.into()).await, 401);
        assert_eq!(tells(&hub), []);
    }

    #[tokio::test]
    async fn a_hosts_or_an_agents_token_is_refused_and_tells_nobody() {
        let mut tokens = Tokens::new("tok".into());
        tokens.scoped = vec![
            ("of-host".into(), Scope::Host("h".into())),
            ("of-agents".into(), Scope::Agents("h".into())),
        ];
        let store = Store::open(Path::new(":memory:")).unwrap();
        let hub: Shared = Arc::new(Mutex::new(Hub::new(store).unwrap()));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let app = router_shared(hub.clone(), tokens);
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let body = || json!({ "names": ["a"] }).to_string();
        for token in ["of-host", "of-agents"] {
            assert_eq!(send(&base, token, body()).await, 403, "{token}");
        }
        assert_eq!(tells(&hub), []);
        assert_eq!(send(&base, "tok", body()).await, 200);
        assert_eq!(tells(&hub).len(), 1);
    }

    #[test]
    fn the_hub_cuts_the_names() {
        let names = |all: &[&str]| named(&all.iter().map(|n| n.to_string()).collect::<Vec<_>>());
        assert_eq!(
            names(&["state/tasks/task:p/1", "a b\nc\u{1b}[31m`@x`é"]).unwrap(),
            "state/tasks/task:p/1, a_b_c__31m__x__"
        );
        assert_eq!(names(&[&"x".repeat(500)]).unwrap().len(), MOST_CHARS);
        let many = names(&["n"; 50]).unwrap();
        assert_eq!(many.matches('n').count(), MOST_NAMES + 1, "{many}");
        assert!(many.ends_with(" and more"));
        assert_eq!(names(&["n"; 20]).unwrap(), ["n"; 20].join(", "));
    }

    #[test]
    fn the_log_has_a_line_a_minute_at_most() {
        let (mut said, start) = (Said::default(), Instant::now());
        let at = |s| start + Duration::from_secs(s);
        let logged = [0, 1, 59, 60, 61, 120].map(|s| said.may_log(at(s)));
        assert_eq!(logged, [true, false, false, true, false, true]);
    }
}
