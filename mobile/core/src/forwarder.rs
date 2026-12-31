//! A listener on 127.0.0.1 that carries the web view's requests and sockets to the hub, so the
//! board runs as it does in a browser. Any app on the phone can reach a loopback port, so a
//! connection is served, and the hub dialled, only when its first request shows this launch's
//! secret. What follows on that connection is bytes of whoever showed it.

use std::collections::VecDeque;
use std::fmt;
use std::net::{Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::task::{Context, Poll, Waker};
use std::time::Duration;

use subtle::ConstantTimeEq;
use tokio::io::{AsyncReadExt, AsyncWriteExt, Interest};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{broadcast, oneshot};
use tokio::task::{JoinHandle, JoinSet};
use zeroize::Zeroizing;

use crate::hubs::Paired;
use crate::link::hex;
use crate::noise::{self, Failure, Tunnel};

/// The longest request head read before the secret is seen.
const MAX_HEAD: usize = 16 * 1024;
const HEAD_TIME: Duration = Duration::from_secs(5);
/// Connections that have not shown the secret; a new one beyond them ends the oldest, so who only
/// holds connections open keeps the web view out of none.
const MAX_UNPROVEN: usize = 32;
/// How often in a row the hub must refuse before the web view is told: the board stops at a 401,
/// and one handshake cut short (a suspended app, a hub that restarts) looks like a refusal.
const REFUSALS: usize = 4;
const REFUSAL_PAUSE: Duration = Duration::from_millis(500);

/// Stops listening, and ends every connection, when dropped.
pub struct Forwarder {
    port: u16,
    secret: Arc<Zeroizing<String>>,
    task: JoinHandle<()>,
    /// Who the listener accepted, for [`Forwarder::alive`].
    accepted: broadcast::Sender<SocketAddr>,
}

impl Drop for Forwarder {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// Without the secret.
impl fmt::Debug for Forwarder {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Forwarder(127.0.0.1:{})", self.port)
    }
}

impl Forwarder {
    pub(crate) async fn start(hub: Paired) -> std::io::Result<Self> {
        let mut random = Zeroizing::new([0; 32]);
        getrandom::fill(&mut *random).map_err(|_| std::io::Error::other("no random bytes"))?;
        let secret = Arc::new(Zeroizing::new(hex(&*random)));
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
        let port = listener.local_addr()?.port();
        let door = Arc::new(Door {
            port,
            secret: secret.clone(),
            hub,
        });
        let (accepted, _) = broadcast::channel(64);
        let task = tokio::spawn(accept(listener, door, accepted.clone()));
        Ok(Self {
            port,
            secret,
            task,
            accepted,
        })
    }

    /// Loses the listener, as a suspension can: for the device tests.
    #[cfg(debug_assertions)]
    pub fn lose_port(&self) {
        self.task.abort();
    }

    /// Whether this forwarder still holds its port: the system can take a suspended app's socket
    /// away, and another app can then listen there. A connection is made and awaited at our own
    /// listener; nothing is sent over it.
    pub async fn alive(&self) -> bool {
        let mut accepted = self.accepted.subscribe();
        let ours = async {
            let probe = TcpStream::connect((Ipv4Addr::LOCALHOST, self.port))
                .await
                .ok()?;
            let from = probe.local_addr().ok()?;
            loop {
                match accepted.recv().await {
                    Ok(peer) if peer == from => return Some(()),
                    Ok(_) | Err(broadcast::error::RecvError::Lagged(_)) => {}
                    Err(broadcast::error::RecvError::Closed) => return None,
                }
            }
        };
        let found = tokio::time::timeout(Duration::from_secs(1), ours).await;
        matches!(found, Ok(Some(())))
    }

    /// The origin the web view stays on: navigation anywhere else is not the app's page.
    pub fn origin(&self) -> String {
        format!("http://127.0.0.1:{}", self.port)
    }

    /// The one address the web view is opened at: it sets the cookie and goes on to the board.
    /// It holds the secret, so it goes to the web view and nowhere else.
    pub fn launch_url(&self) -> String {
        format!("{}/__launch?k={}", self.origin(), self.secret.as_str())
    }
}

async fn accept(listener: TcpListener, door: Arc<Door>, accepted: broadcast::Sender<SocketAddr>) {
    // Oldest first; dropping one's end ends its wait for the head.
    let mut unproven = VecDeque::<oneshot::Sender<()>>::new();
    // Dropped with this task, and every connection with it.
    let mut connections = JoinSet::new();
    loop {
        while connections.try_join_next().is_some() {}
        let client = match listener.accept().await {
            Ok((client, peer)) => {
                let _ = accepted.send(peer);
                client
            }
            Err(_) => {
                tokio::time::sleep(Duration::from_secs(1)).await;
                continue;
            }
        };
        unproven.retain(|u| !u.is_closed());
        if unproven.len() >= MAX_UNPROVEN {
            unproven.pop_front();
        }
        let (held, evicted) = oneshot::channel();
        unproven.push_back(held);
        connections.spawn(serve(client, door.clone(), evicted));
    }
}

struct Door {
    port: u16,
    secret: Arc<Zeroizing<String>>,
    hub: Paired,
}

/// What a request's head earns.
#[derive(Debug, PartialEq, Eq)]
enum Verdict {
    /// The launch address: set the cookie.
    Launch,
    /// Our web view's: carry it to the hub.
    Carry,
    Refuse,
}

impl Door {
    fn cookie(&self) -> String {
        // Named for the port: cookies of 127.0.0.1 are shared by all of its ports.
        format!("af_launch_{}", self.port)
    }

    fn judge(&self, request: &httparse::Request<'_, '_>) -> Verdict {
        let values = |name: &'static str| {
            request
                .headers
                .iter()
                .filter(move |h| h.name.eq_ignore_ascii_case(name))
                .map(|h| h.value)
        };
        let host = format!("127.0.0.1:{}", self.port);
        let origin = format!("http://{host}");
        // A name that resolves to 127.0.0.1 is not this app's page, and nor is another page.
        if !values("host").eq([host.as_bytes()]) || values("origin").any(|o| o != origin.as_bytes())
        {
            return Verdict::Refuse;
        }
        if let Some(shown) = request.path.and_then(|p| p.strip_prefix("/__launch?k=")) {
            return match request.method == Some("GET") && same(shown.as_bytes(), &self.secret) {
                true => Verdict::Launch,
                false => Verdict::Refuse,
            };
        }
        let name = self.cookie();
        let shown = values("cookie")
            .filter_map(|v| std::str::from_utf8(v).ok())
            .flat_map(|v| v.split(';'))
            .filter_map(|c| c.trim().split_once('='))
            .any(|(n, v)| n == name && same(v.as_bytes(), &self.secret));
        match shown {
            true => Verdict::Carry,
            false => Verdict::Refuse,
        }
    }
}

fn same(shown: &[u8], secret: &str) -> bool {
    bool::from(shown.ct_eq(secret.as_bytes()))
}

/// The bytes read so far and what they earn, once they hold a whole head.
async fn read_head(client: &mut TcpStream, door: &Door) -> Option<(Zeroizing<Vec<u8>>, Verdict)> {
    // All of it up front, so that no copy of a cookie is left behind by a growing buffer.
    let mut head = Zeroizing::new(Vec::with_capacity(MAX_HEAD));
    let mut some = Zeroizing::new([0; 2048]);
    while head.len() < MAX_HEAD {
        let room = (MAX_HEAD - head.len()).min(some.len());
        let n = client.read(&mut some[..room]).await.ok()?;
        if n == 0 {
            return None;
        }
        head.extend_from_slice(&some[..n]);
        let mut headers = [httparse::EMPTY_HEADER; 64];
        let mut request = httparse::Request::new(&mut headers);
        match request.parse(&head) {
            Ok(httparse::Status::Partial) => {}
            Ok(httparse::Status::Complete(_)) => {
                let verdict = door.judge(&request);
                return Some((head, verdict));
            }
            Err(_) => return None,
        }
    }
    None
}

async fn serve(mut client: TcpStream, door: Arc<Door>, evicted: oneshot::Receiver<()>) {
    let head = tokio::select! {
        head = tokio::time::timeout(HEAD_TIME, read_head(&mut client, &door)) => head,
        _ = evicted => return,
    };
    // Too slow, too long or no request at all: not a byte back.
    let Ok(Some((head, verdict))) = head else {
        return;
    };
    match verdict {
        Verdict::Refuse => answer(client, "403 Forbidden", "", "text/plain", "").await,
        Verdict::Launch => {
            // Not a redirect: the app's page starts this navigation, from another site, and iOS
            // then sends no `SameSite=Strict` cookie with what a redirect leads to. A page of this
            // origin moves on by itself, and that request is the site's own.
            let set = Zeroizing::new(format!(
                "Set-Cookie: {}={}; HttpOnly; SameSite=Strict; Path=/\r\n\
                 Referrer-Policy: no-referrer\r\n",
                door.cookie(),
                door.secret.as_str()
            ));
            // The board's page wants a token and sends it; the hub reads none from a phone.
            let on = "<!doctype html><meta http-equiv=\"refresh\" content=\"0;url=/#token=phone\">";
            answer(client, "200 OK", &set, "text/html", on).await;
        }
        Verdict::Carry => match dial(&door.hub, &client).await {
            // Asked again here: the page may have given it up while the hub admitted.
            _ if gone(&client) => {}
            Ok(tunnel) => {
                let _ = tunnel.carry(client, &head).await;
            }
            Err(why) => {
                let status = match why {
                    Failure::Unreachable => "503 Service Unavailable",
                    Failure::NotThisHub => "502 Bad Gateway",
                    Failure::Refused => "401 Unauthorized",
                };
                answer(client, status, "", "text/plain", &why.to_string()).await;
            }
        },
    }
}

/// A connection for one request, of which the hub has seen nothing until it is admitted: so
/// dialling again sends nothing twice. Not again for a `client` that is [`gone`].
async fn dial(hub: &Paired, client: &TcpStream) -> Result<Tunnel, Failure> {
    for _ in 1..REFUSALS {
        match noise::dial(&hub.peer(), &[]).await {
            Err(Failure::Refused) => tokio::time::sleep(REFUSAL_PAUSE).await,
            done => return done,
        }
        if gone(client) {
            return Err(Failure::Refused);
        }
    }
    noise::dial(&hub.peer(), &[]).await
}

/// Whether the web view has closed its side: it gave the request up, and what the person does
/// next is a request of its own, so this one must not reach the hub late. Seen also behind bytes
/// not read yet. A client that only ends its sending counts too, as it does in `Tunnel::carry`.
fn gone(client: &TcpStream) -> bool {
    let ready = std::pin::pin!(client.ready(Interest::READABLE));
    let now = ready.poll(&mut Context::from_waker(Waker::noop()));
    matches!(now, Poll::Ready(Ok(ready)) if ready.is_read_closed())
}

async fn answer(mut client: TcpStream, status: &str, headers: &str, kind: &str, body: &str) {
    let text = Zeroizing::new(format!(
        "HTTP/1.1 {status}\r\n{headers}Content-Type: {kind}; charset=utf-8\r\n\
         Content-Length: {}\r\nConnection: close\r\nCache-Control: no-store\r\n\r\n{body}",
        body.len()
    ));
    let _ = client.write_all(text.as_bytes()).await;
    let _ = client.shutdown().await;
    // What the client still sends is read away, or closing would reset and lose the answer.
    let drain = async {
        let mut sink = [0; 2048];
        while matches!(client.read(&mut sink).await, Ok(1..)) {}
    };
    let _ = tokio::time::timeout(Duration::from_secs(1), drain).await;
}

#[cfg(test)]
mod tests;
