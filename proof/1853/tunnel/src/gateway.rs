//! In front of the hub: its own port, Noise only. It puts the hub's token on each request, so
//! the token never reaches a phone.

use std::sync::Arc;

use anyhow::Result;
use http_body_util::BodyExt;
use http_body_util::{Empty, Full, combinators::BoxBody};
use hyper::body::{Bytes, Incoming};
use hyper::header::{AUTHORIZATION, HeaderValue, SEC_WEBSOCKET_PROTOCOL};
use hyper::service::service_fn;
use hyper::{Request, Response, StatusCode};
use hyper_util::rt::TokioIo;
use tokio::net::{TcpListener, TcpStream};

pub struct Config {
    pub private: Vec<u8>,
    pub phones: Vec<Vec<u8>>,
    pub hub: String,
    pub token: String,
}

type Body = BoxBody<Bytes, hyper::Error>;

pub async fn run(listener: TcpListener, config: Config) -> Result<()> {
    let config = Arc::new(config);
    loop {
        let (wire, _) = listener.accept().await?;
        let config = config.clone();
        tokio::spawn(async move {
            if let Err(e) = serve(wire, config).await {
                eprintln!("gateway: {e:#}");
            }
        });
    }
}

async fn serve(mut wire: TcpStream, config: Arc<Config>) -> Result<()> {
    let noise = crate::respond(&mut wire, &config.private, &config.phones).await?;
    let (near, far) = tokio::io::duplex(64 * 1024);
    let service = service_fn(move |req| pass(req, config.clone()));
    let http = hyper::server::conn::http1::Builder::new()
        .serve_connection(TokioIo::new(far), service)
        .with_upgrades();
    let carried = crate::carry(near, wire, noise);
    tokio::pin!(carried);
    tokio::select! {
        done = &mut carried => done,
        // An upgraded socket outlives the HTTP connection's future.
        done = http => {
            done?;
            carried.await
        }
    }
}

/// The request as the hub's board would send it with the token.
fn with_token(req: &mut Request<Incoming>, token: &str) -> Result<()> {
    let headers = req.headers_mut();
    headers.remove("cookie");
    let mut bearer = HeaderValue::from_str(&format!("Bearer {token}"))?;
    bearer.set_sensitive(true);
    headers.insert(AUTHORIZATION, bearer);
    // A pane's WebSocket carries it beside its subprotocol.
    let offered: Vec<String> = headers
        .get_all(SEC_WEBSOCKET_PROTOCOL)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(','))
        .map(|p| p.trim())
        .map(|p| match p.starts_with("token.") {
            true => format!("token.{}", crate::hex(token.as_bytes())),
            false => p.to_owned(),
        })
        .collect();
    if !offered.is_empty() {
        headers.insert(
            SEC_WEBSOCKET_PROTOCOL,
            HeaderValue::from_str(&offered.join(", "))?,
        );
    }
    Ok(())
}

async fn pass(mut req: Request<Incoming>, config: Arc<Config>) -> Result<Response<Body>> {
    with_token(&mut req, &config.token)?;
    let hub = match TcpStream::connect(&config.hub).await {
        Ok(hub) => hub,
        Err(_) => {
            let body = Full::new(Bytes::from_static(b"hub not reachable"));
            let mut r = Response::new(body.map_err(|never| match never {}).boxed());
            *r.status_mut() = StatusCode::BAD_GATEWAY;
            return Ok(r);
        }
    };
    let (mut send, conn) = hyper::client::conn::http1::handshake(TokioIo::new(hub)).await?;
    tokio::spawn(async move {
        let _ = conn.with_upgrades().await;
    });
    let phone_upgrade = hyper::upgrade::on(&mut req);
    let mut answer = send.send_request(req).await?;
    if answer.status() == StatusCode::SWITCHING_PROTOCOLS {
        let hub_upgrade = hyper::upgrade::on(&mut answer);
        tokio::spawn(async move {
            let (Ok(a), Ok(b)) = tokio::join!(phone_upgrade, hub_upgrade) else {
                return;
            };
            let _ = tokio::io::copy_bidirectional(&mut TokioIo::new(a), &mut TokioIo::new(b)).await;
        });
        let empty = Empty::<Bytes>::new()
            .map_err(|never| match never {})
            .boxed();
        return Ok(answer.map(|_| empty));
    }
    Ok(answer.map(|body| body.boxed()))
}
