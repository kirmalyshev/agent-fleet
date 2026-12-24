//! In the app: a listener on 127.0.0.1 that carries the page's requests and sockets to the
//! gateway. Any app on the phone can reach a loopback port, so a connection is served only when
//! its first request has the cookie made from this launch's secret.

use std::sync::Arc;
use std::time::Duration;

use anyhow::{Result, bail};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

const MAX_HEAD: usize = 16 * 1024;
const HEAD_TIME: Duration = Duration::from_secs(10);
const COOKIE: &str = "af_launch";

pub struct Pairing {
    pub gateway: String,
    pub hub_public: Vec<u8>,
    pub private: Vec<u8>,
}

pub struct Forwarder {
    listener: std::net::TcpListener,
    port: u16,
    secret: String,
    pairing: Pairing,
}

impl Forwarder {
    pub fn bind(pairing: Pairing) -> Result<Self> {
        let listener = std::net::TcpListener::bind(("127.0.0.1", 0))?;
        listener.set_nonblocking(true)?;
        let port = listener.local_addr()?.port();
        let mut secret = [0; 32];
        getrandom::fill(&mut secret).map_err(|e| anyhow::anyhow!("no random bytes: {e}"))?;
        Ok(Self {
            listener,
            port,
            secret: crate::hex(&secret),
            pairing,
        })
    }

    pub fn origin(&self) -> String {
        format!("http://127.0.0.1:{}", self.port)
    }

    /// The one address the web view is opened at: it sets the cookie.
    pub fn launch_url(&self) -> String {
        format!("{}/__launch?k={}", self.origin(), self.secret)
    }

    pub async fn run(self) -> Result<()> {
        let listener = TcpListener::from_std(self.listener.try_clone()?)?;
        let this = Arc::new(self);
        loop {
            let (client, _) = listener.accept().await?;
            let this = this.clone();
            tokio::spawn(async move {
                if let Err(e) = this.serve(client).await {
                    eprintln!("forwarder: {e:#}");
                }
            });
        }
    }

    async fn serve(&self, mut client: TcpStream) -> Result<()> {
        let head = tokio::time::timeout(HEAD_TIME, read_head(&mut client)).await??;
        let text = String::from_utf8_lossy(&head);
        let mut lines = text.split("\r\n");
        let mut request = lines.next().unwrap_or_default().split(' ');
        let method = request.next().unwrap_or_default();
        let target = request.next().unwrap_or_default();
        let headers: Vec<(&str, &str)> = lines
            .filter_map(|l| l.split_once(':'))
            .map(|(n, v)| (n, v.trim()))
            .collect();
        let header = |name: &'static str| {
            headers
                .iter()
                .filter(move |(n, _)| n.eq_ignore_ascii_case(name))
                .map(|(_, v)| *v)
        };

        // A name that resolves to 127.0.0.1 is not this app's page.
        let host = format!("127.0.0.1:{}", self.port);
        if !header("host").eq([host.as_str()]) {
            return answer(&mut client, "403 Forbidden", "", "").await;
        }
        if method == "GET" && target == format!("/__launch?k={}", self.secret) {
            let set = format!(
                "Set-Cookie: {COOKIE}={}; HttpOnly; SameSite=Strict; Path=/\r\nLocation: /#token=phone\r\n",
                self.secret
            );
            return answer(&mut client, "303 See Other", &set, "").await;
        }
        let wanted = format!("{COOKIE}={}", self.secret);
        let is_ours = header("cookie")
            .flat_map(|v| v.split(';'))
            .any(|c| same(c.trim().as_bytes(), wanted.as_bytes()));
        if !is_ours {
            return answer(&mut client, "403 Forbidden", "", "").await;
        }

        match self.tunnel().await {
            Ok((wire, noise)) => {
                let (read, write) = client.into_split();
                let whole = tokio::io::join(std::io::Cursor::new(head).chain(read), write);
                crate::carry(whole, wire, noise).await
            }
            // The board says so itself once it is loaded; before that there is only this page.
            Err(e) if method == "GET" && target == "/" => {
                answer(
                    &mut client,
                    "503 Service Unavailable",
                    "Content-Type: text/html; charset=utf-8\r\nRetry-After: 3\r\n",
                    "<!doctype html><meta name=viewport content='width=device-width'><meta http-equiv=refresh content=3><h1>hub not reachable</h1>",
                )
                .await?;
                bail!(e)
            }
            Err(e) => Err(e),
        }
    }

    async fn tunnel(&self) -> Result<(TcpStream, snow::StatelessTransportState)> {
        let p = &self.pairing;
        let mut wire = tokio::time::timeout(HEAD_TIME, TcpStream::connect(&p.gateway)).await??;
        let noise = crate::initiate(&mut wire, &p.private, &p.hub_public).await?;
        Ok((wire, noise))
    }
}

async fn read_head(client: &mut TcpStream) -> Result<Vec<u8>> {
    let mut head = Vec::new();
    let mut some = [0; 2048];
    loop {
        let n = client.read(&mut some).await?;
        if n == 0 {
            bail!("closed before a request");
        }
        head.extend_from_slice(&some[..n]);
        // What follows the head in the same read goes on with it.
        if head.windows(4).any(|w| w == b"\r\n\r\n") {
            return Ok(head);
        }
        if head.len() > MAX_HEAD {
            bail!("a head over {MAX_HEAD} bytes");
        }
    }
}

async fn answer(client: &mut TcpStream, status: &str, headers: &str, body: &str) -> Result<()> {
    let text = format!(
        "HTTP/1.1 {status}\r\n{headers}Content-Length: {}\r\nConnection: close\r\nCache-Control: no-store\r\n\r\n{body}",
        body.len()
    );
    client.write_all(text.as_bytes()).await?;
    client.shutdown().await?;
    Ok(())
}

fn same(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0, |acc, (x, y)| acc | (x ^ y)) == 0
}
