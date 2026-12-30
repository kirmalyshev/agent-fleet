//! The herdr side of the port: herdr's socket API, newline-delimited JSON, one request per
//! connection, and the one call and subscribe every multiplexer answers (`herdr_call`).

use std::path::Path;

use anyhow::{Context, Result};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, Lines};
use tokio::net::UnixStream;
use tokio::net::unix::{OwnedReadHalf, OwnedWriteHalf};

use super::Mux;

pub(super) mod view;

/// herdr socket protocol this build understands.
pub const HERDR_PROTOCOL: u64 = 22;

/// An open subscription. herdr ends it when the client hangs up, so the write half lives here
/// too; Orca's and tmux's are the shared poller's diffs (`mux::Feed`).
pub(crate) enum Sub {
    Herdr {
        lines: Lines<BufReader<OwnedReadHalf>>,
        _wr: OwnedWriteHalf,
    },
    Polled(crate::mux::Feed),
}

impl Sub {
    /// The next event line; `None` when the multiplexer ended the subscription.
    pub(crate) async fn next_line(&mut self) -> Result<Option<String>> {
        match self {
            Sub::Herdr { lines, .. } => Ok(lines.next_line().await?),
            Sub::Polled(f) => Ok(f.next().await),
        }
    }
}

/// A request the multiplexer certainly did not act on: never sent, or refused (herdr's error
/// answer; an Orca refusal before acting, `orca::REFUSED`). Any other failure leaves it unknown.
#[derive(Debug)]
pub(crate) struct NotTaken(pub(crate) String);

impl std::fmt::Display for NotTaken {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for NotTaken {}

/// Beside [`NotTaken`], of a request of which not one byte was sent: the one failure after which
/// it may be sent again. A refusal has none, and neither has a connection that broke later.
#[derive(Debug)]
pub(crate) struct NotReached(pub(crate) std::io::ErrorKind);

impl std::fmt::Display for NotReached {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("nothing was sent")
    }
}

impl std::error::Error for NotReached {}

/// The connection broke while the request was written: how much of it arrived is not known.
#[derive(Debug)]
pub(crate) struct WriteBroke;

impl std::fmt::Display for WriteBroke {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("the connection broke while the request was sent")
    }
}

impl NotTaken {
    /// The refusal's own code, never one quoted in its message. Shapes: herdr's
    /// `herdr <method>: {"code":..,"message":..}`; `orca|tmux|t3code <what>: <code>: ..`; bare `<code>: ..`.
    fn code(&self) -> Option<String> {
        let s = self.0.as_str();
        if s.starts_with("herdr ") {
            let (_, err) = s.split_once(": ")?;
            let v: Value = serde_json::from_str(err).ok()?;
            return v["code"].as_str().map(str::to_string);
        }
        let rest = if s.starts_with("orca ") || s.starts_with("tmux ") || s.starts_with("t3code ") {
            s.split_once(": ")?.1
        } else {
            s
        };
        rest.split(':').next().map(str::to_string)
    }
}

/// A herdr that accepts and never replies must not outlast a caller's deadline (#420); the
/// timeout is not `NotTaken`, since the request may have been acted on.
async fn send(sock: &Path, method: &str, params: Value) -> Result<(Value, Sub)> {
    send_within(sock, method, params, limit(method)).await
}

/// How long herdr may take to answer `method`. It answers `worktree.create` only once the tree
/// is checked out, which on a loaded host takes minutes: given up on, the spawn fails and the
/// tree still lands (#1387).
fn limit(method: &str) -> std::time::Duration {
    if method == "worktree.create" {
        crate::state::START_TREE
    } else {
        super::CALL_TIMEOUT
    }
}

/// Connects and writes what the socket takes at once, with nothing between the two: herdr 0.9.5
/// reads a request it finds when it accepts the connection, and one that comes later only 100 ms
/// after (#1748). An `await` between them is such a delay. Neither call blocks: a full backlog is
/// an error. The request is in the socket when this returns, up to the count it returns.
fn connect_and_write(sock: &Path, req: &[u8]) -> std::io::Result<(UnixStream, usize)> {
    use rustix::net::{AddressFamily, SocketAddrUnix, SocketType};
    let fd = rustix::net::socket(AddressFamily::UNIX, SocketType::STREAM, None)?;
    // macOS makes no socket close-on-exec and non-blocking in one call.
    rustix::io::fcntl_setfd(&fd, rustix::io::FdFlags::CLOEXEC)?;
    let stream = std::os::unix::net::UnixStream::from(fd);
    stream.set_nonblocking(true)?;
    rustix::net::connect(&stream, &SocketAddrUnix::new(sock)?)?;
    // Before the write: an error of this function says that nothing was sent (`NotReached`).
    let stream = UnixStream::from_std(stream)?;
    let sent = match rustix::io::write(&stream, req) {
        Err(rustix::io::Errno::AGAIN) => 0,
        written => written?,
    };
    Ok((stream, sent))
}

async fn send_within(
    sock: &Path,
    method: &str,
    params: Value,
    within: std::time::Duration,
) -> Result<(Value, Sub)> {
    let req = json!({ "id": "fleet", "method": method, "params": params });
    let req = format!("{req}\n").into_bytes();
    let (stream, sent) = connect_and_write(sock, &req).map_err(|e| {
        let why = format!("connect herdr at {}: {e}", sock.display());
        anyhow::Error::new(NotReached(e.kind())).context(NotTaken(why))
    })?;
    let (rd, mut wr) = stream.into_split();
    wr.write_all(&req[sent..]).await.context(WriteBroke)?;
    let mut lines = BufReader::new(rd).lines();
    let line = tokio::time::timeout(within, lines.next_line())
        .await
        .with_context(|| format!("herdr did not reply to {method} within {within:?}"))??
        .with_context(|| format!("herdr closed the connection on {method}"))?;
    let mut res: Value = serde_json::from_str(&line)?;
    if let Some(err) = res.get("error") {
        return Err(NotTaken(format!("herdr {method}: {err}")).into());
    }
    Ok((res["result"].take(), Sub::Herdr { lines, _wr: wr }))
}

/// The process serving `sock`, by its pid and, where the system tells it, its start.
pub(super) async fn server(sock: &Path) -> Result<String> {
    // The peer of a connected socket is whoever listens on it: nothing is asked.
    let stream = UnixStream::connect(sock).await?;
    let pid = stream.peer_cred()?.pid().context("herdr: no peer pid")?;
    let started = crate::platform::started_exact(pid.try_into()?)
        .context("herdr: no start time of the server process")?;
    Ok(format!("{pid} {started}"))
}

/// `pane.get`: herdr's own word on whether it has `pane`.
pub(super) async fn lists(mux: &Mux, pane: &str) -> Result<bool> {
    match herdr_call(mux, "pane.get", json!({ "pane_id": pane })).await {
        Ok(_) => Ok(true),
        Err(e) if mux_gone(&e, &["pane_not_found"]) => Ok(false),
        Err(e) => Err(e),
    }
}

/// The agent an `agent.get` reply describes, or `None` when its pane holds none: herdr 0.9.5
/// omits the inner `agent` key for a named pane back at its shell (#402), and may send `null`.
pub(crate) fn running_agent(got: &Value) -> Option<&Value> {
    got.get("agent")
        .filter(|a| a.get("agent").is_some_and(|k| !k.is_null()))
}

/// Whether the mux refused `e`'s call with one of `codes` — the exact `*_not_found` the call
/// may answer (`pane_not_found`, Orca's `terminal_not_found`, `workspace_not_found`,
/// `agent_not_found`): the named thing is already gone, which on a close is the goal met.
/// Only the refusing error itself is asked — a `not_found` inside any other failure's text
/// (`method_not_found`, a message quoting a code) is a real error, never "gone".
pub(crate) fn mux_gone(e: &anyhow::Error, codes: &[&str]) -> bool {
    e.chain()
        .filter_map(|c| c.downcast_ref::<NotTaken>())
        .any(|n| n.code().is_some_and(|c| codes.contains(&c.as_str())))
}

/// One call in herdr's vocabulary, answered by `mux`.
pub async fn herdr_call(mux: &Mux, method: &str, params: Value) -> Result<Value> {
    crate::quiet::note_typing(method, &params, chrono::Utc::now());
    match mux {
        Mux::Herdr(sock) => Ok(send(sock, method, params).await?.0),
        Mux::Orca(o) => o.call(method, params).await,
        Mux::Tmux(t) => t.call(method, params).await,
        Mux::T3Code(t) => t.call(method, params).await,
        Mux::Joined(j) => j.call(method, params).await,
    }
}

pub(crate) async fn herdr_subscribe(mux: &Mux, subscriptions: Value) -> Result<Sub> {
    match mux {
        Mux::Herdr(sock) => Ok(send(
            sock,
            "events.subscribe",
            json!({ "subscriptions": subscriptions }),
        )
        .await?
        .1),
        Mux::Orca(o) => Ok(Sub::Polled(o.subscribe(&subscriptions).await?)),
        Mux::Tmux(t) => Ok(Sub::Polled(t.subscribe(&subscriptions).await?)),
        Mux::T3Code(t) => Ok(Sub::Polled(t.subscribe(&subscriptions).await?)),
        Mux::Joined(j) => j.subscribe(&subscriptions).await,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_request_is_in_the_socket_before_anything_can_be_awaited() {
        use std::io::Read;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sock");
        let listener = std::os::unix::net::UnixListener::bind(&path).unwrap();
        let (_stream, sent) = connect_and_write(&path, b"ping\n").unwrap();
        assert_eq!(sent, 5);
        let (mut got, _) = listener.accept().unwrap();
        got.set_nonblocking(true).unwrap();
        let mut bytes = [0; 8];
        assert_eq!(
            got.read(&mut bytes).unwrap(),
            5,
            "a read at accept finds it"
        );
    }

    #[tokio::test]
    async fn a_request_larger_than_the_socket_takes_at_once_arrives_whole() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sock");
        let listener = tokio::net::UnixListener::bind(&path).unwrap();
        let server = tokio::spawn(async move {
            let (got, _) = listener.accept().await.unwrap();
            let (rd, mut wr) = got.into_split();
            let line = BufReader::new(rd).lines().next_line().await.unwrap();
            wr.write_all(b"{\"result\":{}}\n").await.unwrap();
            line.unwrap()
        });
        let text = "x".repeat(1 << 20);
        let params = json!({ "text": text });
        herdr_call(&Mux::herdr(&path), "pane.send_text", params)
            .await
            .unwrap();
        let line: Value = serde_json::from_str(&server.await.unwrap()).unwrap();
        assert_eq!(line["params"]["text"], text);
    }

    #[tokio::test]
    async fn a_herdr_that_never_replies_ends_at_the_deadline() {
        let dir = tempfile::tempdir().unwrap();
        let sock = dir.path().join("h.sock");
        let _l = tokio::net::UnixListener::bind(&sock).unwrap();
        let e = send_within(
            &sock,
            "agent.get",
            json!({}),
            std::time::Duration::from_millis(50),
        )
        .await
        .err()
        .unwrap();
        assert!(e.to_string().contains("did not reply to agent.get"), "{e}");
        assert!(!mux_gone(&e, &[""]), "a stalled call is not a refusal");
    }

    /// #2879: the log names how a typing call failed; the kind cannot hold what was typed.
    #[tokio::test]
    async fn each_way_a_call_fails_has_a_kind_of_its_own() {
        use std::io::ErrorKind;

        use crate::mux::view::Broke;
        let dir = tempfile::tempdir().unwrap();
        let sock = dir.path().join("h.sock");
        let kind = async |text: &str| {
            let wait = std::time::Duration::from_millis(300);
            let asked = send_within(&sock, "pane.send_text", json!({ "text": text }), wait);
            Broke::of(&asked.await.err().unwrap())
        };
        assert_eq!(kind("a").await, Broke::NothingSent(ErrorKind::NotFound));
        // It never listens. A listener that was closed may take one more: a child that another
        // test just started holds it until its exec.
        let (family, stream) = (
            rustix::net::AddressFamily::UNIX,
            rustix::net::SocketType::STREAM,
        );
        let silent = rustix::net::socket(family, stream, None).unwrap();
        let at = rustix::net::SocketAddrUnix::new(&sock).unwrap();
        rustix::net::bind(&silent, &at).unwrap();
        assert_eq!(
            kind("a").await,
            Broke::NothingSent(ErrorKind::ConnectionRefused)
        );

        std::fs::remove_file(&sock).unwrap();
        let listener = tokio::net::UnixListener::bind(&sock).unwrap();
        assert_eq!(kind("a").await, Broke::NoAnswer);
        // The one that nobody answered.
        drop(listener.accept().await.unwrap());
        let answer = async |reads: bool, reply: &str| {
            let (stream, _) = listener.accept().await.unwrap();
            let (rd, mut wr) = stream.into_split();
            if reads {
                BufReader::new(rd).lines().next_line().await.unwrap();
            }
            wr.write_all(reply.as_bytes()).await.unwrap();
        };
        let (got, ()) = tokio::join!(kind("a"), answer(true, ""));
        assert!(matches!(got, Broke::Ended(_)), "{got}");
        let (got, ()) = tokio::join!(kind("a"), answer(true, "{\"error\":{\"code\":\"x\"}}\n"));
        assert_eq!(got, Broke::Refused);
        // More than the socket takes at once, and nobody reads it.
        let large = "k".repeat(4_000_000);
        let (got, ()) = tokio::join!(kind(&large), answer(false, ""));
        assert!(matches!(got, Broke::Writing(Some(_))), "{got}");
    }

    /// #1387: a create answered well after the ordinary limit is the spawn's tree; any other
    /// call that slow is still given up on.
    #[tokio::test(start_paused = true)]
    async fn a_slow_worktree_create_is_waited_for() {
        let dir = tempfile::tempdir().unwrap();
        let sock = dir.path().join("h.sock");
        let l = tokio::net::UnixListener::bind(&sock).unwrap();
        tokio::spawn(async move {
            loop {
                let (s, _) = l.accept().await.unwrap();
                tokio::spawn(async move {
                    let (rd, mut wr) = s.into_split();
                    let _req = BufReader::new(rd).lines().next_line().await;
                    tokio::time::sleep(super::super::CALL_TIMEOUT * 3).await;
                    let _ = wr.write_all(b"{\"result\":{\"made\":true}}\n").await;
                });
            }
        });
        let mux = Mux::herdr(sock);
        let got = herdr_call(&mux, "worktree.create", json!({})).await;
        assert_eq!(got.unwrap()["made"], true);
        let e = herdr_call(&mux, "agent.get", json!({})).await.unwrap_err();
        assert!(e.to_string().contains("did not reply to agent.get"), "{e}");
    }

    #[test]
    fn mux_gone_reads_the_code_not_the_message() {
        let herdr = |code: &str, msg: &str| {
            anyhow::Error::from(NotTaken(format!(
                "herdr pane.close: {}",
                json!({ "code": code, "message": msg })
            )))
        };
        assert!(mux_gone(&herdr("pane_not_found", "x"), &["pane_not_found"]));
        assert!(!mux_gone(
            &herdr("pane_wedged", "pane_not_found"),
            &["pane_not_found"]
        ));
        let t3 = anyhow::Error::from(NotTaken(
            "t3code t3_thread_interrupt: pane_not_found: gone".into(),
        ));
        assert!(mux_gone(&t3, &["pane_not_found"]));
        let tmux = anyhow::Error::from(NotTaken("tmux kill-pane: pane_not_found: gone".into()));
        assert!(mux_gone(&tmux, &["pane_not_found"]));
        let quoted = anyhow::Error::from(NotTaken("orca x: pane_refused: pane_not_found".into()));
        assert!(!mux_gone(&quoted, &["pane_not_found"]));
        let bare = anyhow::Error::from(NotTaken("workspace_not_found: no window".into()));
        assert!(mux_gone(&bare, &["workspace_not_found"]));
    }
}
