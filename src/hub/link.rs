//! The one-time codes that sign a browser in to the board (#2170): `agent-fleet ui --link`, and
//! the address `ui` itself gives the browser. A code is made, hashed and compared as a phone's
//! pairing code, and is held in memory alone, as its hash: a restart drops it. No limit on
//! wrong codes: 128 random bits are not guessed, and a limit would shut out a good link.

use std::collections::VecDeque;
use std::net::{IpAddr, SocketAddr};
use std::sync::{Arc, Mutex, MutexGuard};

use anyhow::Result;
use axum::Json;
use axum::body::Bytes;
use axum::extract::connect_info::Connected;
use axum::extract::{ConnectInfo, Extension, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::serve::IncomingStream;
use serde::Deserialize;
use serde_json::{Value, json};
use subtle::ConstantTimeEq;

use super::phones::{CODE_LIFE, CodeHash, Moment, hash, hex, new_code};
use super::{Scope, Shared, Tokens, error, operator_only, panes, reject};

/// Codes open at once; one more ends the oldest.
const OPEN_MAX: usize = 3;

/// The two ends of a connection to the hub.
#[derive(Clone, Copy)]
pub(super) struct Ends {
    peer: SocketAddr,
    local: Option<SocketAddr>,
}

impl Ends {
    fn user(&self) -> Option<u32> {
        crate::platform::peer_user(self.peer, self.local?)
    }
}

impl Connected<IncomingStream<'_, super::AtOnce>> for Ends {
    fn connect_info(stream: IncomingStream<'_, super::AtOnce>) -> Self {
        Ends {
            peer: *stream.remote_addr(),
            local: stream.io().local_addr().ok(),
        }
    }
}

/// A code's hash, its end, and the one user it signs in, when it is bound to one (#2209).
type Open = (CodeHash, Moment, Option<u32>);

/// What a shown code is.
#[derive(Debug, PartialEq)]
enum Taken {
    Signed,
    Gone,
    OtherUser,
}

/// The codes not used yet.
#[derive(Default)]
pub(super) struct Links(Mutex<VecDeque<Open>>);

impl Links {
    fn open(&self, now: Moment) -> MutexGuard<'_, VecDeque<Open>> {
        let mut open = self.0.lock().unwrap_or_else(|e| e.into_inner());
        open.retain(|(_, until, _)| !now.reached(*until));
        open
    }

    /// A new code. It is shown once: only its hash stays.
    fn offer(&self, now: Moment, user: Option<u32>) -> Result<String> {
        let code = hex(&new_code()?);
        let mut open = self.open(now);
        if open.len() == OPEN_MAX {
            open.pop_front();
        }
        open.push_back((hash(code.as_bytes()), now.after(CODE_LIFE), user));
        Ok(code)
    }

    /// Takes `shown`: one code, one sign-in. Another user's try (`user` asks who shows it)
    /// does not use a bound one up.
    fn take(&self, shown: &str, now: Moment, user: impl FnOnce() -> Option<u32>) -> Taken {
        let shown = hash(shown.as_bytes());
        let mut open = self.open(now);
        let Some(i) = open.iter().position(|(h, ..)| bool::from(h.ct_eq(&shown))) else {
            return Taken::Gone;
        };
        if open[i].2.is_some_and(|owner| user() != Some(owner)) {
            return Taken::OtherUser;
        }
        open.remove(i);
        Taken::Signed
    }
}

/// Whether a connection comes from this computer with no proxy that says so.
fn direct(peer: SocketAddr, headers: &HeaderMap) -> bool {
    peer.ip().to_canonical().is_loopback()
        && !headers.contains_key("forwarded")
        && !headers.contains_key("x-forwarded-for")
}

/// `POST /ui/code`, behind the token check. With `{"here": true}`, asked for a browser on this
/// computer, the code is for the user of this connection alone, when it comes straight over
/// loopback and the system says who that is.
pub(super) async fn make(
    Extension(links): Extension<Arc<Links>>,
    Extension(scope): Extension<Scope>,
    ends: Option<Extension<ConnectInfo<Ends>>>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    if let Err(r) = operator_only(&scope) {
        return reject(r);
    }
    let here = serde_json::from_slice::<Value>(&body).is_ok_and(|b| b["here"] == true);
    let user = ends
        .filter(|Extension(ConnectInfo(e))| here && direct(e.peer, &headers))
        .and_then(|Extension(ConnectInfo(e))| e.user());
    match links.offer(Moment::now(), user) {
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
    ends: Option<Extension<ConnectInfo<Ends>>>,
    headers: HeaderMap,
    Json(shown): Json<Shown>,
) -> Response {
    if !panes::same_origin(&headers) {
        return error(StatusCode::FORBIDDEN, "not this hub's own page");
    }
    let user = || ends.and_then(|Extension(ConnectInfo(e))| e.user());
    match links.take(&shown.code, Moment::now(), user) {
        Taken::Signed => {}
        Taken::Gone => {
            return error(
                StatusCode::GONE,
                "this link was used already or is older than 10 minutes",
            );
        }
        Taken::OtherUser => {
            return error(
                StatusCode::CONFLICT,
                "this link was made for another user of this computer",
            );
        }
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
    ConnectInfo(ends): ConnectInfo<Ends>,
    State(hub): State<Shared>,
    headers: HeaderMap,
) -> Response {
    let host = headers.get(header::HOST).and_then(|v| v.to_str().ok());
    let here = direct(ends.peer, &headers) && host.is_some_and(is_loopback);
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
    use std::path::Path;
    use std::time::Duration;

    use reqwest::header::ORIGIN;
    use serde_json::Value;

    use super::*;
    use crate::hub::{Hub, router_shared};
    use crate::store::Store;

    #[test]
    fn a_bound_code_is_refused_to_another_user_and_still_signs_in_its_own() {
        let links = Links::default();
        let now = Moment::now();
        let code = links.offer(now, Some(1000)).unwrap();
        // Another user, and a connection whose user cannot be read.
        for other in [Some(1001), None] {
            assert_eq!(links.take(&code, now, || other), Taken::OtherUser);
        }
        assert_eq!(links.take(&code, now, || Some(1000)), Taken::Signed);
        assert_eq!(links.take(&code, now, || Some(1000)), Taken::Gone);
    }

    /// Served as the hub serves: the code `ui` asks for signs in this same user, and a server
    /// that knows no connection's ends refuses a bound one.
    #[tokio::test]
    async fn a_code_for_this_computer_signs_in_the_user_who_asked() {
        let hub = Arc::new(Mutex::new(Hub::new(Store::memory().unwrap()).unwrap()));
        let app = router_shared(
            hub,
            Tokens::load("shared".into(), Path::new("/nonexistent")).unwrap(),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let app = app.into_make_service_with_connect_info::<Ends>();
        tokio::spawn(async move { axum::serve(crate::hub::AtOnce(listener), app).await });
        let client = reqwest::Client::new();
        let made = client.post(format!("{base}/ui/code")).bearer_auth("shared");
        let made: Value = made
            .json(&json!({ "here": true }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let swap = client
            .post(format!("{base}/ui/sign-in"))
            .header(ORIGIN, &base);
        let swap = swap
            .json(&json!({ "code": made["code"] }))
            .send()
            .await
            .unwrap();
        assert_eq!(swap.status(), 200);
    }

    #[test]
    fn a_code_is_good_once_for_ten_minutes_and_not_after_a_restart() {
        let links = Links::default();
        let now = Moment::now();
        let code = links.offer(now, None).unwrap();
        assert_eq!(code.len(), 32);
        assert!(links.take("0".repeat(32).as_str(), now, || None) == Taken::Gone);
        // Another hub process has none of them.
        assert!(Links::default().take(&code, now, || None) == Taken::Gone);
        assert_eq!(links.take(&code, now, || None), Taken::Signed);
        assert_eq!(links.take(&code, now, || None), Taken::Gone);

        let late = links.offer(now, None).unwrap();
        assert_eq!(
            links.take(&late, now.after(CODE_LIFE), || None),
            Taken::Gone
        );
        let in_time = links.offer(now, None).unwrap();
        assert_eq!(
            links.take(
                &in_time,
                now.after(CODE_LIFE - Duration::from_secs(1)),
                || None
            ),
            Taken::Signed
        );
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
            let peer = ConnectInfo(Ends {
                peer: peer.parse().unwrap(),
                local: None,
            });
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
        let codes: Vec<String> = (0..4).map(|_| links.offer(now, None).unwrap()).collect();
        assert_eq!(links.take(&codes[0], now, || None), Taken::Gone);
        for code in &codes[1..] {
            assert_eq!(links.take(code, now, || None), Taken::Signed);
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
