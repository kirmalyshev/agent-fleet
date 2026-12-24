//! Throwaway (#1853 step 1). A byte stream inside Noise XK: the phone knows the hub's public
//! key, the hub checks the phone's. One TCP connection for each loopback connection.

pub mod forwarder;
pub mod gateway;

use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use snow::{Builder, HandshakeState, StatelessTransportState};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::TcpStream;

const PATTERN: &str = "Noise_XK_25519_ChaChaPoly_BLAKE2s";
const PROLOGUE: &[u8] = b"agent-fleet-proof-1";
const MAX_MESSAGE: usize = 65535;
const TAG: usize = 16;
const HANDSHAKE_TIME: Duration = Duration::from_secs(10);

pub struct Keys {
    pub private: Vec<u8>,
    pub public: Vec<u8>,
}

fn builder<'a>() -> Result<Builder<'a>> {
    Ok(Builder::new(PATTERN.parse()?))
}

pub fn keypair() -> Result<Keys> {
    let pair = builder()?.generate_keypair()?;
    Ok(Keys {
        private: pair.private,
        public: pair.public,
    })
}

pub fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

pub fn unhex(text: &str) -> Result<Vec<u8>> {
    let text = text.trim();
    if !text.len().is_multiple_of(2) || !text.is_ascii() {
        bail!("not hex");
    }
    (0..text.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&text[i..i + 2], 16).context("not hex"))
        .collect()
}

async fn send<W: AsyncWrite + Unpin>(w: &mut W, message: &[u8]) -> Result<()> {
    let mut framed = Vec::with_capacity(2 + message.len());
    framed.extend_from_slice(&u16::try_from(message.len())?.to_be_bytes());
    framed.extend_from_slice(message);
    w.write_all(&framed).await?;
    w.flush().await?;
    Ok(())
}

async fn receive<R: AsyncRead + Unpin>(r: &mut R) -> Result<Vec<u8>> {
    let mut len = [0; 2];
    r.read_exact(&mut len).await?;
    let mut message = vec![0; usize::from(u16::from_be_bytes(len))];
    r.read_exact(&mut message).await?;
    Ok(message)
}

async fn write_step(stream: &mut TcpStream, noise: &mut HandshakeState) -> Result<()> {
    let mut out = vec![0; MAX_MESSAGE];
    let n = noise.write_message(&[], &mut out)?;
    send(stream, &out[..n]).await
}

async fn read_step(stream: &mut TcpStream, noise: &mut HandshakeState) -> Result<()> {
    let message = receive(stream).await?;
    let mut out = vec![0; MAX_MESSAGE];
    noise.read_message(&message, &mut out)?;
    Ok(())
}

/// The phone's side of the handshake.
pub async fn initiate(
    stream: &mut TcpStream,
    private: &[u8],
    hub_public: &[u8],
) -> Result<StatelessTransportState> {
    let mut noise = builder()?
        .prologue(PROLOGUE)?
        .local_private_key(private)?
        .remote_public_key(hub_public)?
        .build_initiator()?;
    tokio::time::timeout(HANDSHAKE_TIME, async {
        write_step(stream, &mut noise).await?;
        read_step(stream, &mut noise).await?;
        write_step(stream, &mut noise).await
    })
    .await??;
    Ok(noise.into_stateless_transport_mode()?)
}

/// The hub's side. A key that is not in `allowed` is dropped without an answer.
pub async fn respond(
    stream: &mut TcpStream,
    private: &[u8],
    allowed: &[Vec<u8>],
) -> Result<StatelessTransportState> {
    let mut noise = builder()?
        .prologue(PROLOGUE)?
        .local_private_key(private)?
        .build_responder()?;
    tokio::time::timeout(HANDSHAKE_TIME, async {
        read_step(stream, &mut noise).await?;
        write_step(stream, &mut noise).await?;
        read_step(stream, &mut noise).await
    })
    .await??;
    let phone = noise.get_remote_static().context("no phone key")?;
    if !allowed.iter().any(|k| k == phone) {
        bail!("unknown phone key");
    }
    Ok(noise.into_stateless_transport_mode()?)
}

/// Carries `plain` over `wire` until either side ends.
pub async fn carry<P>(plain: P, wire: TcpStream, noise: StatelessTransportState) -> Result<()>
where
    P: AsyncRead + AsyncWrite + Unpin + Send,
{
    let noise = Arc::new(noise);
    let (mut plain_in, mut plain_out) = tokio::io::split(plain);
    let (mut wire_in, mut wire_out) = wire.into_split();
    // One counter a direction: Noise gives each its own key, and TCP keeps the order.
    let seal = {
        let noise = noise.clone();
        async move {
            let mut clear = vec![0; MAX_MESSAGE - TAG];
            let mut sealed = vec![0; MAX_MESSAGE];
            for nonce in 0u64.. {
                let n = plain_in.read(&mut clear).await?;
                if n == 0 {
                    break;
                }
                let m = noise.write_message(nonce, &clear[..n], &mut sealed)?;
                send(&mut wire_out, &sealed[..m]).await?;
            }
            anyhow::Ok(())
        }
    };
    let open = async move {
        let mut clear = vec![0; MAX_MESSAGE];
        for nonce in 0u64.. {
            let sealed = receive(&mut wire_in).await?;
            let n = noise.read_message(nonce, &sealed, &mut clear)?;
            plain_out.write_all(&clear[..n]).await?;
            plain_out.flush().await?;
        }
        anyhow::Ok(())
    };
    tokio::select! {
        done = seal => done,
        done = open => done,
    }
}
