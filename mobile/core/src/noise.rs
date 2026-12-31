//! One connection to a hub: `Noise_XK_25519_ChaChaPoly_BLAKE2s` through `snow`, each message
//! after its length in two bytes (docs/PROTOCOL.md, "Phones").

use std::fmt;
use std::time::Duration;

use snow::{Builder, HandshakeState, StatelessTransportState};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::time::{Instant, timeout_at};
use zeroize::Zeroizing;

pub(crate) const PATTERN: &str = "Noise_XK_25519_ChaChaPoly_BLAKE2s";
pub(crate) const PROLOGUE: &[u8] = b"agent-fleet-phone/1";
const MAX_MESSAGE: usize = 65535;
const TAG: usize = 16;
/// The longest handshake message the hub takes.
pub(crate) const MAX_HANDSHAKE: usize = 512;
/// For the connect and the handshake together. The hub gives the handshake 10 s.
pub(crate) const PATIENCE: Duration = Duration::from_secs(10);
/// How often in a row a hub must refuse a paired phone before it is believed: the board stops at
/// a refusal, and a kept board is dropped.
pub(crate) const REFUSALS: usize = 4;
pub(crate) const REFUSAL_PAUSE: Duration = Duration::from_millis(500);

/// Why there is no connection. The hub closes without a word, so this is told from where it
/// closed. A hub that is full or restarting can look like either refusal, and so can a handshake
/// that a suspended app left: try again before believing it ([`dial_paired`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Failure {
    /// Nothing answered in time.
    Unreachable,
    /// Something answered, or hung up, without proving it holds the hub's key.
    NotThisHub,
    /// The hub does not let this phone in: it was removed, or its code is used or too old.
    Refused,
}

impl fmt::Display for Failure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Failure::Unreachable => "hub not reachable",
            Failure::NotThisHub => "what answered is not this hub",
            Failure::Refused => "the hub does not let this phone in",
        })
    }
}

impl std::error::Error for Failure {}

/// Who calls whom: the hub's public key and address, and the phone's private key for it.
pub(crate) struct Peer<'a> {
    pub address: &'a str,
    pub hub_key: &'a [u8; 32],
    pub private: &'a [u8; 32],
}

/// A connection the hub admitted.
pub(crate) struct Tunnel {
    wire: TcpStream,
    noise: StatelessTransportState,
}

pub(crate) fn keypair() -> Option<(Zeroizing<[u8; 32]>, [u8; 32])> {
    let pair = Builder::new(PATTERN.parse().ok()?)
        .generate_keypair()
        .ok()?;
    let public = pair.public.as_slice().try_into().ok()?;
    let secret = Zeroizing::new(pair.private);
    let private = Zeroizing::new(secret.as_slice().try_into().ok()?);
    Some((private, public))
}

/// A paired phone's connection, each try given `each`. Until the hub admits it, it has seen
/// nothing of what the connection is for, so dialling again sends nothing twice. Not again once
/// nobody `wants` it.
pub(crate) async fn dial_paired(
    peer: &Peer<'_>,
    each: Duration,
    wants: impl Fn() -> bool,
) -> Result<Tunnel, Failure> {
    let once = async || {
        let done = tokio::time::timeout(each, dial(peer, &[])).await;
        done.unwrap_or(Err(Failure::Unreachable))
    };
    for _ in 1..REFUSALS {
        match once().await {
            Err(Failure::Refused) => tokio::time::sleep(REFUSAL_PAUSE).await,
            done => return done,
        }
        if !wants() {
            return Err(Failure::Refused);
        }
    }
    once().await
}

/// `payload` goes encrypted to the hub with the phone's key: nothing, or a code and a name.
pub(crate) async fn dial(peer: &Peer<'_>, payload: &[u8]) -> Result<Tunnel, Failure> {
    let deadline = Instant::now() + PATIENCE;
    // Before any byte is sent: a phone that cannot start says so as unreachable.
    let mut noise = initiator(peer).map_err(|_| Failure::Unreachable)?;
    let mut wire = match timeout_at(deadline, TcpStream::connect(peer.address)).await {
        Ok(Ok(wire)) => wire,
        _ => return Err(Failure::Unreachable),
    };
    let _ = wire.set_nodelay(true);

    // Only the holder of the hub's private key can make the second message.
    let proven = async {
        say(&mut wire, &mut noise, &[]).await?;
        let second = receive(&mut wire, MAX_HANDSHAKE).await.ok()?;
        noise.read_message(&second, &mut [0; MAX_HANDSHAKE]).ok()
    };
    match timeout_at(deadline, proven).await {
        Err(_) => return Err(Failure::Unreachable),
        Ok(None) => return Err(Failure::NotThisHub),
        Ok(Some(_)) => {}
    }

    let admitted = async {
        say(&mut wire, &mut noise, payload)
            .await
            .ok_or(Failure::Refused)?;
        let noise = noise
            .into_stateless_transport_mode()
            .map_err(|_| Failure::NotThisHub)?;
        let welcome = receive(&mut wire, MAX_HANDSHAKE)
            .await
            .map_err(|_| Failure::Refused)?;
        match noise.read_message(0, &welcome, &mut [0; MAX_HANDSHAKE]) {
            Ok(0) => Ok::<_, Failure>(noise),
            _ => Err(Failure::NotThisHub),
        }
    };
    let noise = timeout_at(deadline, admitted)
        .await
        .map_err(|_| Failure::Unreachable)??;
    Ok(Tunnel { wire, noise })
}

fn initiator(peer: &Peer<'_>) -> Result<HandshakeState, snow::Error> {
    Builder::new(PATTERN.parse()?)
        .prologue(PROLOGUE)?
        .local_private_key(peer.private)?
        .remote_public_key(peer.hub_key)?
        .build_initiator()
}

async fn say(wire: &mut TcpStream, noise: &mut HandshakeState, payload: &[u8]) -> Option<()> {
    let mut out = [0; MAX_HANDSHAKE];
    let n = noise.write_message(payload, &mut out).ok()?;
    send(wire, &out[..n]).await.ok()
}

pub(crate) async fn send<W: AsyncWrite + Unpin>(w: &mut W, message: &[u8]) -> std::io::Result<()> {
    let length = u16::try_from(message.len()).map_err(std::io::Error::other)?;
    let mut framed = Vec::with_capacity(2 + message.len());
    framed.extend_from_slice(&length.to_be_bytes());
    framed.extend_from_slice(message);
    w.write_all(&framed).await
}

/// One frame of at most `max` bytes; a longer one is refused before it is read.
pub(crate) async fn receive<R: AsyncRead + Unpin>(
    r: &mut R,
    max: usize,
) -> std::io::Result<Vec<u8>> {
    let mut length = [0; 2];
    r.read_exact(&mut length).await?;
    let length = usize::from(u16::from_be_bytes(length));
    if length > max {
        return Err(std::io::ErrorKind::InvalidData.into());
    }
    let mut message = vec![0; length];
    r.read_exact(&mut message).await?;
    Ok(message)
}

impl Tunnel {
    /// Carries `plain` to the hub and back until either side ends, `first` going ahead of it. A
    /// frame that does not decrypt ends it, and nothing of that frame is passed on.
    pub(crate) async fn carry<P>(self, plain: P, first: &[u8]) -> std::io::Result<()>
    where
        P: AsyncRead + AsyncWrite + Unpin,
    {
        let Tunnel { wire, noise } = self;
        let (mut plain_in, mut plain_out) = tokio::io::split(plain);
        let (mut wire_in, mut wire_out) = wire.into_split();
        // A counter for each direction, which has a key of its own. The hub's 0 said "admitted".
        let seal = async {
            let mut sealed = vec![0; MAX_MESSAGE];
            let mut nonce = 0u64;
            let mut put = async |clear: &[u8]| -> std::io::Result<()> {
                let n = noise
                    .write_message(nonce, clear, &mut sealed)
                    .map_err(std::io::Error::other)?;
                nonce += 1;
                send(&mut wire_out, &sealed[..n]).await
            };
            for chunk in first.chunks(MAX_MESSAGE - TAG) {
                put(chunk).await?;
            }
            let mut clear = vec![0; MAX_MESSAGE - TAG];
            loop {
                let n = plain_in.read(&mut clear).await?;
                if n == 0 {
                    return Ok::<_, std::io::Error>(());
                }
                put(&clear[..n]).await?;
            }
        };
        let open = async {
            let mut clear = vec![0; MAX_MESSAGE];
            for nonce in 1u64.. {
                let sealed = receive(&mut wire_in, MAX_MESSAGE).await?;
                let n = noise
                    .read_message(nonce, &sealed, &mut clear)
                    .map_err(std::io::Error::other)?;
                plain_out.write_all(&clear[..n]).await?;
                plain_out.flush().await?;
            }
            Ok::<_, std::io::Error>(())
        };
        tokio::select! {
            done = seal => done,
            done = open => done,
        }
    }
}

#[cfg(test)]
mod tests;
