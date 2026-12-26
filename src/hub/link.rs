//! The one-time codes that sign a browser in to the board (#2170): `agent-fleet ui --link`, and
//! the address `ui` itself gives the browser. A code is made, hashed and compared as a phone's
//! pairing code, and is held in memory alone, as its hash: a restart drops it. No limit on
//! wrong codes: 128 random bits are not guessed, and a limit would shut out a good link.

use std::collections::VecDeque;
use std::net::{IpAddr, SocketAddr};
use std::sync::{Arc, Mutex, MutexGuard};

use anyhow::Result;
use axum::Json;
use axum::extract::{ConnectInfo, Extension, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use serde::Deserialize;
use serde_json::json;
use subtle::ConstantTimeEq;

use super::phones::{CODE_LIFE, CodeHash, Moment, hash, hex, new_code};
use super::{Scope, Shared, Tokens, error, operator_only, panes, reject};

/// Codes open at once; one more ends the oldest.
const OPEN_MAX: usize = 3;

/// The codes not used yet, each with the moment it ends.
#[derive(Default)]
pub(super) struct Links(Mutex<VecDeque<(CodeHash, Moment)>>);

impl Links {
    fn open(&self, now: Moment) -> MutexGuard<'_, VecDeque<(CodeHash, Moment)>> {
        let mut open = self.0.lock().unwrap_or_else(|e| e.into_inner());
        open.retain(|(_, until)| !now.reached(*until));
        open
    }

    /// A new code. It is shown once: only its hash stays.
    fn offer(&self, now: Moment) -> Result<String> {
        let code = hex(&new_code()?);
        let mut open = self.open(now);
        if open.len() == OPEN_MAX {
            open.pop_front();
        }
        open.push_back((hash(code.as_bytes()), now.after(CODE_LIFE)));
        Ok(code)
    }

    /// Whether `shown` is a code still open. It is gone with this look: one code, one sign-in.
    fn take(&self, shown: &str, now: Moment) -> bool {
        let shown = hash(shown.as_bytes());
        let mut open = self.open(now);
        let found = open.iter().position(|(h, _)| bool::from(h.ct_eq(&shown)));
        found.and_then(|i| open.remove(i)).is_some()
    }
}

/// `POST /ui/code`, behind the token check.
pub(super) async fn make(
    Extension(links): Extension<Arc<Links>>,
    Extension(scope): Extension<Scope>,
) -> Response {
    if let Err(r) = operator_only(&scope) {
        return reject(r);
    }
    match links.offer(Moment::now()) {
        Ok(code) => Json(json!({ "code": code })).into_response(),
        Err(e) => error(StatusCode::INTERNAL_SERVER_ERROR, &format!("{e:#}")),
    }
}

#[derive(Deserialize)]
pub(super) struct Shown {
    code: String,
}

/// `POST /ui/sign-in`, without a token: the code stands for it. Only the hub's own page may ask.
pub(super) async fn sign_in(
    Extension((links, tokens)): Extension<(Arc<Links>, Arc<Tokens>)>,
    headers: HeaderMap,
    Json(shown): Json<Shown>,
) -> Response {
    if !panes::same_origin(&headers) {
        return error(StatusCode::FORBIDDEN, "not this hub's own page");
    }
    if !links.take(&shown.code, Moment::now()) {
        return error(
            StatusCode::GONE,
            "this link was used already or is older than 10 minutes",
        );
    }
    let no_store = [(header::CACHE_CONTROL, "no-store")];
    (no_store, Json(json!({ "token": tokens.shared() }))).into_response()
}

/// Whether a `Host` header names this computer.
fn is_loopback(host: &str) -> bool {
    // `name:port`, `[v6]:port`, or either without the port.
    let name = match host.strip_prefix('[') {
        Some(v6) => v6.split(']').next().unwrap_or(v6),
        None => host.split(':').next().unwrap_or(host),
    };
    name == "localhost" || name.parse::<IpAddr>().is_ok_and(|ip| ip.is_loopback())
}

/// `GET /ui/fleet`, without a token: the fleet's name, for the command the sign-in page shows.
/// Only for a connection from this computer that asks a loopback address: a proxy on this
/// machine connects from loopback too, and there the page is open to others.
pub(super) async fn fleet(
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    State(hub): State<Shared>,
    headers: HeaderMap,
) -> Response {
    let host = headers.get(header::HOST).and_then(|v| v.to_str().ok());
    let here = peer.ip().to_canonical().is_loopback()
        && host.is_some_and(is_loopback)
        && !headers.contains_key("forwarded")
        && !headers.contains_key("x-forwarded-for");
    let name = hub
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .instance
        .clone();
    match name {
        Some(name) if here => Json(json!({ "name": name })).into_response(),
        _ => error(StatusCode::NOT_FOUND, "no name to show here"),
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use reqwest::header::ORIGIN;
    use serde_json::Value;

    use super::*;
    use crate::hub::{Hub, router_shared};
    use crate::store::Store;

    #[test]
    fn a_code_is_good_once_for_ten_minutes_and_not_after_a_restart() {
        let links = Links::default();
        let now = Moment::now();
        let code = links.offer(now).unwrap();
        assert_eq!(code.len(), 32);
        assert!(!links.take("0".repeat(32).as_str(), now));
        // Another hub process has none of them.
        assert!(!Links::default().take(&code, now));
        assert!(links.take(&code, now));
        assert!(!links.take(&code, now));

        let late = links.offer(now).unwrap();
        assert!(!links.take(&late, now.after(CODE_LIFE)));
        let in_time = links.offer(now).unwrap();
        assert!(links.take(&in_time, now.after(CODE_LIFE - Duration::from_secs(1))));
    }

    #[tokio::test]
    async fn the_fleets_name_is_told_only_on_this_computer_at_a_loopback_address() {
        let mut hub = Hub::new(Store::memory().unwrap()).unwrap();
        hub.instance = Some("blue".into());
        let hub: Shared = Arc::new(Mutex::new(hub));
        let ask = async |peer: &str, host: &str, extra: Option<&str>| {
            let mut headers = HeaderMap::new();
            headers.insert(header::HOST, host.parse().unwrap());
            if let Some(name) = extra {
                let name: header::HeaderName = name.parse().unwrap();
                headers.insert(name, "1.2.3.4".parse().unwrap());
            }
            let peer = ConnectInfo(peer.parse().unwrap());
            fleet(peer, State(hub.clone()), headers).await.status()
        };
        for host in [
            "127.0.0.1:4100",
            "localhost:4100",
            "[::1]:4100",
            "localhost",
        ] {
            assert_eq!(ask("127.0.0.1:5", host, None).await, 200, "{host}");
        }
        assert_eq!(ask("[::ffff:127.0.0.1]:5", "localhost", None).await, 200);
        assert_eq!(ask("192.0.2.1:5", "localhost", None).await, 404);
        assert_eq!(ask("127.0.0.1:5", "board.example.org", None).await, 404);
        assert_eq!(ask("127.0.0.1:5", "localhost.example.org", None).await, 404);
        for name in ["forwarded", "x-forwarded-for"] {
            assert_eq!(ask("127.0.0.1:5", "localhost", Some(name)).await, 404);
        }
    }

    #[test]
    fn a_fourth_code_ends_the_oldest() {
        let links = Links::default();
        let now = Moment::now();
        let codes: Vec<String> = (0..4).map(|_| links.offer(now).unwrap()).collect();
        assert!(!links.take(&codes[0], now));
        for code in &codes[1..] {
            assert!(links.take(code, now));
        }
    }

    #[tokio::test]
    async fn the_shared_token_makes_a_code_and_only_the_hubs_own_page_swaps_it() {
        let dir = tempfile::tempdir().unwrap();
        let table = dir.path().join("tokens");
        std::fs::write(&table, "host:h scoped\n").unwrap();
        let tokens = Tokens::load("shared".into(), &table).unwrap();
        let hub = Arc::new(Mutex::new(Hub::new(Store::memory().unwrap()).unwrap()));
        let app = router_shared(hub, tokens);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let client = reqwest::Client::new();

        let make = async |token: Option<&str>| {
            let req = client.post(format!("{base}/ui/code"));
            let req = match token {
                Some(t) => req.bearer_auth(t),
                None => req,
            };
            let res = req.send().await.unwrap();
            let status = res.status().as_u16();
            (status, res.json::<Value>().await.unwrap())
        };
        assert_eq!(make(None).await.0, 401);
        assert_eq!(make(Some("scoped")).await.0, 403);
        let code = async || {
            let (status, made) = make(Some("shared")).await;
            assert_eq!(status, 200, "{made}");
            made["code"].as_str().unwrap().to_string()
        };

        let swap = async |code: &str, origin: Option<&str>| {
            let req = client.post(format!("{base}/ui/sign-in"));
            let req = req.json(&json!({ "code": code }));
            let req = match origin {
                Some(o) => req.header(ORIGIN, o),
                None => req,
            };
            let res = req.send().await.unwrap();
            let status = res.status().as_u16();
            let cache = res.headers().get(header::CACHE_CONTROL).cloned();
            (status, cache, res.json::<Value>().await.unwrap())
        };
        let first = code().await;
        // Refused before the code is looked at: it stays good.
        for origin in [None, Some("http://elsewhere.example")] {
            assert_eq!(swap(&first, origin).await.0, 403, "{origin:?}");
        }
        let (status, cache, said) = swap(&first, Some(&base)).await;
        assert_eq!(status, 200, "{said}");
        assert_eq!(cache.unwrap(), "no-store");
        assert_eq!(said, json!({ "token": "shared" }));
        let (status, _, said) = swap(&first, Some(&base)).await;
        assert_eq!(status, 410, "{said}");
        assert!(said.get("token").is_none());

        // Two pages with one code at the same moment: one is signed in.
        for _ in 0..20 {
            let both = code().await;
            let (a, b) = tokio::join!(swap(&both, Some(&base)), swap(&both, Some(&base)));
            let mut got = [a.0, b.0];
            got.sort_unstable();
            assert_eq!(got, [200, 410]);
        }

        // A link preview asks with GET, and no code made or used is an event.
        let get = client.get(format!("{base}/ui/sign-in")).send().await;
        assert_eq!(get.unwrap().status().as_u16(), 405);
        let log = client.get(format!("{base}/events")).bearer_auth("shared");
        let log: Value = log.send().await.unwrap().json().await.unwrap();
        assert_eq!(log, json!([]));
    }
}
