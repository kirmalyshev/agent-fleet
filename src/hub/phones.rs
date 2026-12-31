//! The phones' port (#1853): a listener of its own that speaks only Noise XK
//! (docs/PROTOCOL.md, "Phones"). Inside a connection that passed goes HTTP, served by the
//! phones' own router (`routes`). Who may pass is `store`'s to say.

use std::collections::VecDeque;
use std::net::SocketAddr;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Result, bail};
use axum::Router;
use axum::extract::connect_info::Connected;
use axum::serve::IncomingStream;
use snow::{Builder, StatelessTransportState};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, DuplexStream};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{Notify, Semaphore, mpsc, oneshot};

mod routes;
mod store;

use super::{Scope, Shared};
use crate::fleet_config::{MAX_HUB_NAME, PhonesConfig, in_hub_name};
pub(super) use routes::{Door, operator_routes};
pub(super) use store::invisible;
pub(super) use store::{CODE_LIFE, CodeHash, Moment, hash, hex, new_code};
use store::{Phones, PublicKey};

const PATTERN: &str = "Noise_XK_25519_ChaChaPoly_BLAKE2s";
/// Mixed into the handshake: a phone of another version of this protocol does not get past the
/// first message.
const PROLOGUE: &[u8] = b"agent-fleet-phone/1";
/// The longest Noise message there is.
const MAX_MESSAGE: usize = 65535;
const TAG: usize = 16;
/// The longest handshake message taken: room for a code and a device's name.
const MAX_HANDSHAKE: usize = 512;
/// How long a refused address is tried again (a private network that is not up yet).
const BIND_RETRY: Duration = Duration::from_secs(5);

#[derive(Clone, Copy)]
struct Limits {
    /// For the whole handshake.
    handshake: Duration,
    /// Connections that have not passed yet; a new one beyond them ends the oldest.
    pending: usize,
    /// Connections that passed and are still open.
    open: usize,
    /// A connection that carries nothing this long is ended. A pane's socket is pinged every
    /// 30 s, so a live one never is.
    idle: Duration,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            handshake: Duration::from_secs(10),
            pending: 32,
            open: 256,
            idle: Duration::from_secs(10 * 60),
        }
    }
}

/// The machine's host name up to its first dot, as the board already shows it on a phone, in
/// what a link takes; empty when nothing of it is left.
fn default_name(host: &str) -> String {
    let short = host.split('.').next().unwrap_or_default();
    let kept = short.chars().filter(|&c| in_hub_name(c));
    kept.take(MAX_HUB_NAME).collect()
}

/// Listens for phones as `config` says, keeping their keys in `dir`, until the process ends.
/// Nothing here takes the hub down: a key or device file that does not read leaves the port
/// closed, and an address that will not bind is tried again. `operator` is what a paired phone
/// may do.
pub fn start(hub: &Shared, config: PhonesConfig, dir: &Path, operator: Scope) {
    let phones = match Phones::open(dir) {
        Ok(phones) => phones,
        Err(e) => {
            eprintln!("agent-fleet hub: phones: {e:#}; not listening for phones");
            return;
        }
    };
    let address = config.address.unwrap_or_else(|| config.listen.to_string());
    let mut hub_state = hub.lock().unwrap();
    let name = config
        .name
        .unwrap_or_else(|| default_name(&hub_state.local.host));
    hub_state.phones = Some(Door {
        phones: phones.clone(),
        address,
        name,
    });
    drop(hub_state);
    let app = routes::phone_router(hub.clone(), operator);
    listen(config.listen, phones, app, BIND_RETRY);
}

fn listen(addr: SocketAddr, phones: Arc<Phones>, app: Router, retry: Duration) {
    tokio::spawn(async move {
        let mut said = false;
        let listener = loop {
            match TcpListener::bind(addr).await {
                Ok(listener) => break listener,
                Err(e) => {
                    if !std::mem::replace(&mut said, true) {
                        eprintln!(
                            "agent-fleet hub: phones: bind {addr}: {e}; retrying every {retry:?}"
                        );
                    }
                    tokio::time::sleep(retry).await;
                }
            }
        };
        eprintln!("agent-fleet hub: listening for phones on {addr}");
        if let Err(e) = serve(listener, phones, app, Limits::default()).await {
            eprintln!("agent-fleet hub: phones: {e:#}");
        }
    });
}

/// The paired phone at the other end of a connection.
#[derive(Clone)]
pub struct Peer {
    phones: Arc<Phones>,
    key: PublicKey,
}

impl Peer {
    /// Whether it is paired still.
    pub fn still_paired(&self) -> bool {
        self.phones.is_paired(&self.key)
    }

    /// Another for each phone, and the same after a restart. Not its key.
    pub(super) fn mark(&self) -> String {
        use blake2::{Blake2s256, Digest};
        store::hex(&Blake2s256::digest(self.key)[..8])
    }
}

impl PartialEq for Peer {
    fn eq(&self, other: &Self) -> bool {
        self.key == other.key
    }
}

/// Not its key: a log line does not name a phone.
impl std::fmt::Debug for Peer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Peer")
    }
}

/// The connections that passed, as `axum::serve` takes them.
struct Passed {
    streams: mpsc::Receiver<(DuplexStream, Peer)>,
}

impl axum::serve::Listener for Passed {
    type Io = DuplexStream;
    type Addr = Peer;

    async fn accept(&mut self) -> (DuplexStream, Peer) {
        match self.streams.recv().await {
            Some(passed) => passed,
            // The accept loop is gone: there is no next one.
            None => std::future::pending().await,
        }
    }

    fn local_addr(&self) -> std::io::Result<Peer> {
        Err(std::io::ErrorKind::Unsupported.into())
    }
}

impl Connected<IncomingStream<'_, Passed>> for Peer {
    fn connect_info(stream: IncomingStream<'_, Passed>) -> Self {
        stream.remote_addr().clone()
    }
}

async fn serve(
    listener: TcpListener,
    phones: Arc<Phones>,
    app: Router,
    limits: Limits,
) -> Result<()> {
    let (pass, streams) = mpsc::channel(16);
    let passed = Passed { streams };
    let accept = async move {
        // The unfinished handshakes, oldest first; dropping one's end ends it.
        let mut unfinished = VecDeque::<oneshot::Sender<()>>::new();
        let open = Arc::new(Semaphore::new(limits.open));
        // Dropped with this future, and every connection with it.
        let mut connections = tokio::task::JoinSet::new();
        loop {
            while connections.try_join_next().is_some() {}
            let wire = match listener.accept().await {
                Ok((wire, _)) => wire,
                // Out of file descriptors, say: not a reason to stop for good.
                Err(e) => {
                    eprintln!("agent-fleet hub: phones: accept: {e}");
                    tokio::time::sleep(Duration::from_secs(1)).await;
                    continue;
                }
            };
            // Full: the oldest goes. A phone needs a moment, so who only holds connections
            // open keeps none out.
            unfinished.retain(|u| !u.is_closed());
            if unfinished.len() >= limits.pending {
                unfinished.pop_front();
            }
            let (held, evicted) = oneshot::channel::<()>();
            unfinished.push_back(held);
            let (phones, open, pass) = (phones.clone(), open.clone(), pass.clone());
            connections.spawn(async move {
                let mut wire = wire;
                let _ = wire.set_nodelay(true);
                // A refusal is silent, here and in the log.
                let done = tokio::time::timeout(limits.handshake, handshake(&mut wire, &phones));
                // `evicted` is dropped once the handshake is over, which frees its place.
                let done = tokio::select! {
                    done = done => done,
                    _ = evicted => return,
                };
                let Ok(Ok((noise, key))) = done else {
                    return;
                };
                let Ok(_open) = open.try_acquire_owned() else {
                    return;
                };
                let (near, far) = tokio::io::duplex(64 * 1024);
                let peer = Peer {
                    phones: phones.clone(),
                    key,
                };
                if pass.send((far, peer)).await.is_err() {
                    return;
                }
                let _ = carry(wire, near, noise, &phones, key, limits.idle).await;
            });
        }
    };
    tokio::select! {
        () = accept => Ok(()),
        done = axum::serve(passed, app.into_make_service_with_connect_info::<Peer>()) => Ok(done?),
    }
}

async fn send<W: AsyncWrite + Unpin>(w: &mut W, message: &[u8]) -> Result<()> {
    let mut framed = Vec::with_capacity(2 + message.len());
    framed.extend_from_slice(&u16::try_from(message.len())?.to_be_bytes());
    framed.extend_from_slice(message);
    w.write_all(&framed).await?;
    Ok(())
}

/// One frame of at most `max` bytes; a longer one is refused before it is read.
async fn receive<R: AsyncRead + Unpin>(r: &mut R, max: usize) -> Result<Vec<u8>> {
    let mut len = [0; 2];
    r.read_exact(&mut len).await?;
    let len = usize::from(u16::from_be_bytes(len));
    if len > max {
        bail!("frame too long");
    }
    let mut message = vec![0; len];
    r.read_exact(&mut message).await?;
    Ok(message)
}

/// The hub's side of XK. Nothing is written before the first message proves its sender knows
/// this hub's public key, and nothing after the third unless the store admits the phone. The
/// empty transport message at the end says it did.
async fn handshake(
    wire: &mut TcpStream,
    phones: &Arc<Phones>,
) -> Result<(StatelessTransportState, PublicKey)> {
    let mut noise = Builder::new(PATTERN.parse()?)
        .prologue(PROLOGUE)?
        .local_private_key(phones.private_key())?
        .build_responder()?;
    let mut clear = [0; MAX_HANDSHAKE];
    let first = receive(wire, MAX_HANDSHAKE).await?;
    noise.read_message(&first, &mut clear)?;
    let mut out = [0; MAX_HANDSHAKE];
    let n = noise.write_message(&[], &mut out)?;
    send(wire, &out[..n]).await?;
    let third = receive(wire, MAX_HANDSHAKE).await?;
    let n = noise.read_message(&third, &mut clear)?;
    let Some(Ok(key)) = noise.get_remote_static().map(PublicKey::try_from) else {
        bail!("no phone key");
    };
    let noise = noise.into_stateless_transport_mode()?;
    // Off the async threads: admitting can write to disk.
    let (store, payload) = (phones.clone(), clear[..n].to_vec());
    let admit = move || store.admit(key, &payload, Moment::now());
    if !tokio::task::spawn_blocking(admit).await? {
        bail!("refused");
    }
    let n = noise.write_message(0, &[], &mut out)?;
    send(wire, &out[..n]).await?;
    Ok((noise, key))
}

/// Carries `plain` over `wire` until either side ends, the device is removed or nothing moves
/// for `idle`.
async fn carry(
    wire: TcpStream,
    plain: DuplexStream,
    noise: StatelessTransportState,
    phones: &Phones,
    key: PublicKey,
    idle: Duration,
) -> Result<()> {
    // Before the first look: a removal between the handshake and here is seen.
    let mut removals = phones.removals();
    let moved = Notify::new();
    let (mut plain_in, mut plain_out) = tokio::io::split(plain);
    let (mut wire_in, mut wire_out) = wire.into_split();
    // A counter for each direction, which has a key of its own. The hub's 0 said "admitted".
    let seal = async {
        let mut clear = vec![0; MAX_MESSAGE - TAG];
        let mut sealed = vec![0; MAX_MESSAGE];
        for nonce in 1u64.. {
            let n = plain_in.read(&mut clear).await?;
            if n == 0 {
                break;
            }
            let m = noise.write_message(nonce, &clear[..n], &mut sealed)?;
            send(&mut wire_out, &sealed[..m]).await?;
            moved.notify_one();
        }
        anyhow::Ok(())
    };
    let open = async {
        let mut clear = vec![0; MAX_MESSAGE];
        for nonce in 0u64.. {
            let sealed = receive(&mut wire_in, MAX_MESSAGE).await?;
            let n = noise.read_message(nonce, &sealed, &mut clear)?;
            // Nothing a removed phone sent reaches the router from here on.
            if !phones.is_paired(&key) {
                break;
            }
            plain_out.write_all(&clear[..n]).await?;
            moved.notify_one();
        }
        anyhow::Ok(())
    };
    let removed = async { while phones.is_paired(&key) && removals.changed().await.is_ok() {} };
    let quiet = async { while tokio::time::timeout(idle, moved.notified()).await.is_ok() {} };
    // Removal first: it wins over bytes that are ready in the same moment.
    tokio::select! {
        biased;
        () = removed => Ok(()),
        done = seal => done,
        done = open => done,
        () = quiet => Ok(()),
    }
}

/// A phone paired in `dir`, for the hub's own tests of what it may do.
#[cfg(test)]
pub(super) fn test_peer(dir: &Path) -> (Peer, Arc<Phones>) {
    let phones = Phones::open(dir).unwrap();
    let now = Moment::now();
    let store::Offered::Code(code) = phones.offer(now).unwrap() else {
        panic!("paused");
    };
    let key = [7; 32];
    assert!(phones.admit(key, &[&code[..], b"pocket"].concat(), now));
    let peer = Peer {
        phones: phones.clone(),
        key,
    };
    (peer, phones)
}

/// Pairing paused, as five wrong codes leave it.
#[cfg(test)]
pub(super) fn test_pause(phones: &Phones) {
    let now = Moment::now();
    let store::Offered::Code(_) = phones.offer(now).unwrap() else {
        panic!("paused already");
    };
    for _ in 0..5 {
        assert!(!phones.admit([8; 32], &[0; store::CODE_LEN], now));
    }
}

/// What a listening hub holds, for the hub's own tests of the operator's routes.
#[cfg(test)]
pub(super) fn test_door(phones: Arc<Phones>) -> Door {
    Door {
        phones,
        address: "hub.example:7443".into(),
        name: "desk".into(),
    }
}

#[cfg(test)]
pub(super) use routes::phone_router;

#[cfg(test)]
mod tests;
