//! The coordinator's and the leads' panes as terminals on the board (#1397).
//!
//! Output is `herdr terminal session observe` at the pane's own size, one child per socket;
//! input goes over herdr's socket. `terminal session control` is never used: it resizes the
//! pane even without a size, and herdr's own window shows that.
//!
//! The browser names an agent; the hub resolves it to a pane, only for the root coordinator and
//! the domain leads that are up, only on this machine. Nothing typed or shown is logged.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::process::Stdio;
use std::time::{Duration, Instant};

use axum::Json;
use axum::extract::ws::{CloseFrame, Message, WebSocket, WebSocketUpgrade, rejection};
use axum::extract::{Extension, Query, State as AxState};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use futures_util::{SinkExt, StreamExt};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};
use tokio::io::{AsyncBufReadExt, BufReader, Lines};
use tokio::process::{ChildStdin, ChildStdout, Command};
use tokio::sync::mpsc;

use super::{Scope, Shared, Tokens, error, operator_only, reject};
use crate::event::AgentState;
use crate::event::Level;
use crate::host::herdr_call;
use crate::mux::{Mux, running_agent};
use crate::state::State;

/// The WebSocket subprotocol of a pane. The token is offered beside it as `token.<hex>`: a
/// browser cannot set `Authorization` on a WebSocket, and a token never goes in a URL.
pub const PROTOCOL: &str = "agent-fleet.pane";
/// The most one message from the browser may carry, a paste included.
const MAX_INPUT: usize = 1 << 20;
/// How often an open pane is checked for a new size or a new occupant.
const CHECK: Duration = Duration::from_millis(if cfg!(test) { 50 } else { 1000 });
/// A browser that takes nothing for this long is gone.
const STALLED: Duration = Duration::from_secs(30);
/// The lines of history one request reads.
const HISTORY: u32 = 2000;
/// Both wrappers leave the process to init at once: the hub execs its own replacement on every
/// update, and a child it had not reaped by then would stay a zombie. What ends them is the
/// pipe on stdin, closed when the hub drops it, dies or execs. `observe` ignores a closed stdin,
/// so a shell waits on it and ends the observer.
const OBSERVE: &str = r#"exec 3<&0
( "$@" 3<&- & child=$!; exec >/dev/null; cat <&3 >/dev/null; kill $child 2>/dev/null ) &"#;
/// `control` itself leaves on a closed stdin, and herdr then gives the pane its size back.
const CONTROL: &str = r#"exec 3<&0
"$@" <&3 3<&- &"#;
/// The sizes `Fit to this screen` may ask for.
const COLS: std::ops::RangeInclusive<u16> = 20..=500;
const ROWS: std::ops::RangeInclusive<u16> = 5..=200;

/// What this hub's machine can show.
#[derive(Clone)]
pub struct Local {
    pub host: String,
    /// The herdr binary.
    pub herdr: String,
    /// The columns and rows of the terminal `shell_pid` runs on.
    pub size: fn(u32) -> Option<(u16, u16)>,
    /// How often a socket is pinged; one silent for two of these is ended.
    pub ping: Duration,
}

impl Default for Local {
    fn default() -> Self {
        Local {
            host: rustix::system::uname()
                .nodename()
                .to_string_lossy()
                .into_owned(),
            herdr: std::env::var("AGENT_FLEET_HERDR").unwrap_or_else(|_| "herdr".into()),
            size: tty_size,
            ping: Duration::from_secs(30),
        }
    }
}

/// Read off the tty itself: herdr's layout rectangles include borders and a scrollbar that its
/// config turns on and off, and its API names no column count.
fn tty_size(shell_pid: u32) -> Option<(u16, u16)> {
    use std::os::unix::fs::OpenOptionsExt;
    let out = std::process::Command::new("ps")
        .args(["-o", "tty=", "-p", &shell_pid.to_string()])
        .output()
        .ok()?;
    let tty = String::from_utf8(out.stdout).ok()?;
    let tty = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOCTTY | libc::O_NONBLOCK)
        .open(format!("/dev/{}", tty.trim()))
        .ok()?;
    let size = rustix::termios::tcgetwinsize(&tty).ok()?;
    (size.ws_col > 0 && size.ws_row > 0).then_some((size.ws_col, size.ws_row))
}

/// One agent the view offers, as the fold has it.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Seat {
    pub agent: String,
    pub role: Level,
    pub domain: Option<String>,
    pub host: String,
    /// The incarnation: a new one in the same pane is another occupant.
    pub life: String,
    pub state: AgentState,
    #[serde(skip)]
    pub pane: Option<String>,
}

/// The root coordinator, then the domain leads that are up, by declared role and never by name.
pub fn seats(state: &State) -> Vec<Seat> {
    let root = state.coordinator();
    let leads = state.roles.iter().filter_map(|(id, r)| {
        (r.level == Level::DomainLead && Some(id.as_str()) != root).then_some(id.as_str())
    });
    root.into_iter()
        .chain(leads)
        .filter_map(|id| {
            let a = state.agents.get(id)?;
            let r = state.roles.get(id)?;
            Some(Seat {
                agent: id.into(),
                role: r.level,
                domain: r.domain.clone(),
                host: a.host.clone(),
                life: a.life.clone(),
                state: a.state,
                pane: a.pane.clone(),
            })
        })
        .collect()
}

/// `agent:<host>/<session>/<name>`'s session and name.
fn session_and_name(agent: &str) -> Option<(&str, &str)> {
    let mut parts = agent.strip_prefix("agent:")?.splitn(3, '/');
    parts.next()?;
    Some((parts.next()?, parts.next()?))
}

/// The running herdr sessions on this machine, name to socket.
async fn sessions(herdr: &str) -> Result<BTreeMap<String, PathBuf>, String> {
    let mut cmd = herdr_command(herdr);
    cmd.args(["session", "list", "--json"]).kill_on_drop(true);
    let out = tokio::time::timeout(Duration::from_secs(5), cmd.output())
        .await
        .map_err(|_| "herdr did not answer".to_string())?
        .map_err(|e| format!("cannot run herdr on the hub's machine: {e}"))?;
    let v: Value = serde_json::from_slice(&out.stdout)
        .map_err(|_| "herdr did not list its sessions".to_string())?;
    Ok(v["sessions"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|s| s["running"] == true)
        .filter_map(|s| {
            Some((
                s["name"].as_str()?.to_string(),
                PathBuf::from(s["socket_path"].as_str()?),
            ))
        })
        .collect())
}

/// herdr without the pane environment a hub started inside herdr would pass on.
fn herdr_command(herdr: &str) -> Command {
    let mut cmd = Command::new(herdr);
    for var in [
        "HERDR_ENV",
        "HERDR_SOCKET_PATH",
        "HERDR_SESSION",
        "HERDR_PANE_ID",
    ] {
        cmd.env_remove(var);
    }
    cmd
}

/// Where a seat's terminal is, or why the view has none.
#[derive(Debug, Clone)]
struct Target {
    session: String,
    mux: Mux,
    pane: String,
}

fn locate(
    local: &Local,
    seat: &Seat,
    sessions: &Result<BTreeMap<String, PathBuf>, String>,
) -> Result<Target, String> {
    if seat.host != local.host {
        return Err(format!(
            "it runs on host {}; this view reaches only the hub's machine",
            seat.host
        ));
    }
    let pane = seat.pane.clone().ok_or("it has no pane")?;
    let (session, _) = session_and_name(&seat.agent).ok_or("its id names no session")?;
    let sock = sessions.as_ref().map_err(Clone::clone)?.get(session);
    let sock = sock.ok_or_else(|| {
        format!("no herdr session {session} runs here (only herdr panes can be shown)")
    })?;
    Ok(Target {
        session: session.into(),
        mux: Mux::herdr(sock),
        pane,
    })
}

fn seat_of(hub: &Shared, agent: &str) -> (Local, Option<Seat>) {
    let hub = hub.lock().unwrap();
    let seat = seats(&hub.state).into_iter().find(|s| s.agent == agent);
    (hub.local.clone(), seat)
}

/// `GET /board/panes`: who the view shows, and why one has no terminal.
pub(super) async fn get_panes(
    AxState(hub): AxState<Shared>,
    Extension(scope): Extension<Scope>,
) -> Response {
    if let Err(r) = operator_only(&scope) {
        return reject(r);
    }
    let (local, seats) = {
        let hub = hub.lock().unwrap();
        (hub.local.clone(), seats(&hub.state))
    };
    let sessions = sessions(&local.herdr).await;
    let panes: Vec<Value> = seats
        .iter()
        .map(|s| {
            let mut v = json!(s);
            v["reason"] = json!(locate(&local, s, &sessions).err());
            v
        })
        .collect();
    Json(json!({ "panes": panes })).into_response()
}

#[derive(Deserialize)]
pub(super) struct PaneQuery {
    agent: String,
}

/// Only a page this hub served may open a pane: a browser names the page's origin, and another
/// site's cannot be made to match the hub's address.
fn same_origin(headers: &HeaderMap) -> bool {
    let header = |name| headers.get(name).and_then(|v| v.to_str().ok());
    let (Some(origin), Some(host)) = (header(header::ORIGIN), header(header::HOST)) else {
        return false;
    };
    origin
        .strip_prefix("http://")
        .or_else(|| origin.strip_prefix("https://"))
        == Some(host)
}

fn offered_token(headers: &HeaderMap) -> Option<String> {
    let hex = headers
        .get_all(header::SEC_WEBSOCKET_PROTOCOL)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(','))
        .find_map(|p| p.trim().strip_prefix("token."))?;
    let bytes: Option<Vec<u8>> = (0..hex.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(hex.get(i..i + 2)?, 16).ok())
        .collect();
    String::from_utf8(bytes?).ok()
}

/// `GET /board/pane?agent=<id>`, upgraded to a WebSocket. Outside the bearer middleware.
pub(super) async fn open_pane(
    AxState(hub): AxState<Shared>,
    Extension(tokens): Extension<Arc<Tokens>>,
    Query(q): Query<PaneQuery>,
    headers: HeaderMap,
    ws: Result<WebSocketUpgrade, rejection::WebSocketUpgradeRejection>,
) -> Response {
    if !same_origin(&headers) {
        return error(StatusCode::FORBIDDEN, "not this hub's own page");
    }
    let Some(scope) = offered_token(&headers).and_then(|t| tokens.scope_of(&t)) else {
        return error(StatusCode::UNAUTHORIZED, "missing or wrong token");
    };
    if let Err(r) = operator_only(&scope) {
        return reject(r);
    }
    let (local, Some(seat)) = seat_of(&hub, &q.agent) else {
        return error(
            StatusCode::FORBIDDEN,
            "only the coordinator and the domain leads that are up can be opened",
        );
    };
    let target = match locate(&local, &seat, &sessions(&local.herdr).await) {
        Ok(t) => t,
        Err(why) => return error(StatusCode::CONFLICT, &why),
    };
    match ws {
        Ok(ws) => ws
            .protocols([PROTOCOL])
            .max_message_size(MAX_INPUT)
            .on_upgrade(move |socket| serve(socket, hub, local, seat, target)),
        Err(e) => e.into_response(),
    }
}

/// What the browser may send: never a pane id, never a command.
#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum Input {
    /// Bytes as typed.
    Text {
        text: String,
    },
    /// herdr brackets it when the program in the pane asked for bracketed paste.
    Paste {
        text: String,
    },
    /// herdr encodes it for the pane's cursor-key mode.
    Key {
        key: Arrow,
    },
    History,
    /// Hold the pane at this size, which herdr's own window shows too; only on a press.
    Fit {
        cols: u16,
        rows: u16,
    },
    Release,
}

impl Input {
    fn is_plain(&self) -> bool {
        matches!(self, Input::Text { text } if printable(text))
    }
}

fn printable(text: &str) -> bool {
    !text.chars().any(char::is_control)
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
enum Arrow {
    Up,
    Down,
    Left,
    Right,
}

/// Why `seat` is no longer the one in its pane, if so.
fn replaced(hub: &Shared, seat: &Seat) -> Option<String> {
    match seat_of(hub, &seat.agent).1 {
        None => Some("the agent is down or no longer a lead".into()),
        Some(now) if now.pane != seat.pane || now.life != seat.life => {
            Some("the agent was replaced".into())
        }
        Some(_) => None,
    }
}

/// Refused unless the fold still has this agent in this pane and herdr still sees it running
/// there: text must never reach a shell or a new occupant.
async fn still_there(hub: &Shared, seat: &Seat, target: &Target) -> Result<(), String> {
    if let Some(why) = replaced(hub, seat) {
        return Err(why);
    }
    let got = herdr_call(&target.mux, "agent.get", json!({ "target": target.pane }))
        .await
        .map_err(|_| "herdr sees no agent in the pane".to_string())?;
    let agent = running_agent(&got).ok_or("the agent left the pane")?;
    let name = session_and_name(&seat.agent).map(|(_, n)| n);
    if agent["name"].as_str().is_some_and(|n| Some(n) != name) {
        return Err("another agent is in the pane".into());
    }
    Ok(())
}

async fn size_of(local: &Local, target: &Target) -> Result<(u16, u16), String> {
    let got = herdr_call(
        &target.mux,
        "pane.process_info",
        json!({ "pane_id": target.pane }),
    )
    .await
    .map_err(|_| "the pane is closed".to_string())?;
    let pid = got["process_info"]["shell_pid"].as_u64();
    let size = local.size;
    // `size` runs `ps`: not on a worker the other sockets share.
    let read = match pid.and_then(|p| u32::try_from(p).ok()) {
        Some(pid) => tokio::task::spawn_blocking(move || size(pid)).await.ok(),
        None => None,
    };
    read.flatten()
        .ok_or_else(|| "the pane's size cannot be read".into())
}

/// One herdr process of a socket: the pipe whose closing ends it, and what it prints.
struct Held {
    _stdin: ChildStdin,
    lines: Lines<BufReader<ChildStdout>>,
}

/// `terminal session <verb>` on the pane, under `wrapper`.
async fn session(
    local: &Local,
    target: &Target,
    wrapper: &str,
    verb: &str,
    (cols, rows): (u16, u16),
) -> Option<Held> {
    let mut cmd = herdr_command("sh");
    cmd.args(["-c", wrapper, verb, &local.herdr])
        .args(["--session", &target.session, "terminal", "session"])
        .args([verb, &target.pane])
        .args(["--cols", &cols.to_string(), "--rows", &rows.to_string()])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    let mut child = cmd.spawn().ok()?;
    // Taken first: `wait` closes a stdin still in the child.
    let (stdin, stdout) = (child.stdin.take()?, child.stdout.take()?);
    // The shell exits at once, and is reaped here.
    child.wait().await.ok()?;
    Some(Held {
        _stdin: stdin,
        lines: BufReader::new(stdout).lines(),
    })
}

fn gone(why: &str) -> String {
    json!({ "type": "gone", "reason": why }).to_string()
}

fn refused(why: &str) -> String {
    json!({ "type": "refused", "reason": why }).to_string()
}

/// Whether this socket holds the pane's size.
fn fitted(on: bool) -> String {
    json!({ "type": "fit", "on": on }).to_string()
}

/// What the input task passes on to the one that owns the herdr processes.
enum Size {
    Fit(u16, u16),
    Release,
}

async fn serve(socket: WebSocket, hub: Shared, local: Local, seat: Seat, target: Target) {
    let (mut sink, mut stream) = socket.split();
    let (out, mut queued) = mpsc::channel::<Message>(16);
    let writer = tokio::spawn(async move {
        while let Some(message) = queued.recv().await {
            if sink.send(message).await.is_err() {
                return;
            }
        }
        let close = CloseFrame {
            code: 1000,
            reason: "".into(),
        };
        let _ = sink.send(Message::Close(Some(close))).await;
    });
    let heard = Arc::new(Mutex::new(Instant::now()));
    let (sizes, mut resize) = mpsc::channel(4);
    // The socket is read apart from the herdr calls, so a slow one does not hide a pong.
    let (typed, mut inputs) = mpsc::channel(1024);
    let reader = {
        let heard = heard.clone();
        async move {
            while let Some(Ok(message)) = stream.next().await {
                *heard.lock().unwrap_or_else(|e| e.into_inner()) = Instant::now();
                if let Message::Text(text) = message
                    && let Ok(input) = serde_json::from_str::<Input>(&text)
                    && typed.send(input).await.is_err()
                {
                    return;
                }
            }
        }
    };
    // One task types, one call at a time: herdr gets it in the order typed.
    let input = {
        let (hub, seat, target, out) = (hub.clone(), seat.clone(), target.clone(), out.clone());
        async move {
            let mut held = None;
            loop {
                let next = match held.take() {
                    Some(input) => Some(input),
                    None => inputs.recv().await,
                };
                let Some(mut input) = next else { return };
                // A herdr call can take 100 ms while panes render: what was typed meanwhile
                // goes as one write. Enter and every control key stay their own write, so a
                // program cannot read a burst ending in one as a paste.
                while input.is_plain() {
                    let Ok(more) = inputs.try_recv() else { break };
                    match (&mut input, more) {
                        (Input::Text { text }, Input::Text { text: more }) if printable(&more) => {
                            text.push_str(&more)
                        }
                        (_, other) => {
                            held = Some(other);
                            break;
                        }
                    }
                }
                let answer = match input {
                    Input::Release => {
                        let _ = sizes.send(Size::Release).await;
                        None
                    }
                    Input::Fit { cols, rows } => match still_there(&hub, &seat, &target).await {
                        Ok(()) => {
                            let cols = cols.clamp(*COLS.start(), *COLS.end());
                            let rows = rows.clamp(*ROWS.start(), *ROWS.end());
                            let _ = sizes.send(Size::Fit(cols, rows)).await;
                            None
                        }
                        Err(why) => Some(refused(&why)),
                    },
                    other => take(&hub, &seat, &target, other).await,
                };
                if let Some(answer) = answer
                    && out.send(Message::Text(answer.into())).await.is_err()
                {
                    return;
                }
            }
        }
    };
    tokio::select! {
        why = show(&hub, &local, &seat, &target, &out, &mut resize, &heard) => {
            if let Some(why) = why {
                let _ = out.send_timeout(Message::Text(gone(&why).into()), STALLED).await;
            }
        }
        () = reader => {}
        () = input => {}
    }
    drop(out);
    let abort = writer.abort_handle();
    if tokio::time::timeout(STALLED, writer).await.is_err() {
        abort.abort();
    }
}

/// One message from the browser, typed into the pane; `Some` is what to answer.
async fn take(hub: &Shared, seat: &Seat, target: &Target, input: Input) -> Option<String> {
    let pane = &target.pane;
    let (method, params) = match input {
        Input::Text { text } => ("pane.send_text", json!({ "pane_id": pane, "text": text })),
        Input::Paste { text } => (
            "pane.send_input",
            json!({ "pane_id": pane, "text": text, "keys": [] }),
        ),
        Input::Key { key } => ("pane.send_keys", json!({ "pane_id": pane, "keys": [key] })),
        Input::History => {
            let params = json!({
                "pane_id": pane, "source": "recent", "lines": HISTORY,
                "format": "ansi", "strip_ansi": false,
            });
            return Some(match herdr_call(&target.mux, "pane.read", params).await {
                Ok(v) => json!({ "type": "history", "text": v["read"]["text"] }).to_string(),
                Err(_) => refused("herdr could not read the pane"),
            });
        }
        // Sizes are the herdr processes' owner's, not typing.
        Input::Fit { .. } | Input::Release => return None,
    };
    let sent = match still_there(hub, seat, target).await {
        Ok(()) => herdr_call(&target.mux, method, params)
            .await
            .map(|_| ())
            .map_err(|_| "herdr did not take the input".to_string()),
        Err(why) => Err(why),
    };
    sent.err().map(|why| refused(&why))
}

/// The next line of a `control` that is held; never, when none is.
async fn control_line(control: &mut Option<Held>) -> Option<String> {
    match control {
        Some(held) => held.lines.next_line().await.ok().flatten(),
        None => std::future::pending().await,
    }
}

/// Streams the pane until it or its occupant is gone (`Some` says which) or the browser is.
/// Its herdr processes end with it: their stdin pipes are dropped on every way out.
async fn show(
    hub: &Shared,
    local: &Local,
    seat: &Seat,
    target: &Target,
    out: &mpsc::Sender<Message>,
    resize: &mut mpsc::Receiver<Size>,
    heard: &Mutex<Instant>,
) -> Option<String> {
    let mut size = match size_of(local, target).await {
        Ok(s) => s,
        Err(why) => return Some(why),
    };
    let mut check = tokio::time::interval(CHECK);
    check.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut ping = tokio::time::interval_at((Instant::now() + local.ping).into(), local.ping);
    let mut control: Option<Held> = None;
    let send = async |text: String| {
        out.send_timeout(Message::Text(text.into()), STALLED)
            .await
            .ok()
    };
    loop {
        let Some(mut observer) = session(local, target, OBSERVE, "observe", size).await else {
            return Some("cannot run herdr".into());
        };
        loop {
            tokio::select! {
                line = observer.lines.next_line() => {
                    let Ok(Some(line)) = line else {
                        return Some("herdr ended the stream".into());
                    };
                    let v: Value = serde_json::from_str(&line).unwrap_or_default();
                    if v["type"] == "terminal.closed" {
                        return Some(v["reason"].as_str().unwrap_or("the pane closed").into());
                    }
                    send(line).await?;
                }
                line = control_line(&mut control) => {
                    // Its frames are not shown; its end is, with herdr's reason.
                    let v: Value = line.as_deref()
                        .map(|l| serde_json::from_str(l).unwrap_or_default())
                        .unwrap_or_else(|| json!({ "type": "terminal.closed" }));
                    if v["type"] == "terminal.closed" {
                        control = None;
                        send(fitted(false)).await?;
                        let why = v["reason"].as_str().unwrap_or("herdr released the pane");
                        send(refused(why)).await?;
                    }
                }
                Some(asked) = resize.recv() => match asked {
                    Size::Fit(cols, rows) if control.is_none() => {
                        control = session(local, target, CONTROL, "control", (cols, rows)).await;
                        send(fitted(control.is_some())).await?;
                    }
                    Size::Fit(..) => {}
                    Size::Release => {
                        control = None;
                        send(fitted(false)).await?;
                    }
                },
                _ = check.tick() => {
                    if let Some(why) = replaced(hub, seat) {
                        return Some(why);
                    }
                    match size_of(local, target).await {
                        Ok(now) if now != size => {
                            size = now;
                            break;
                        }
                        Ok(_) => {}
                        Err(why) => return Some(why),
                    }
                }
                // A phone that left the network sends no close, and a still pane writes nothing.
                _ = ping.tick() => {
                    let silent = heard.lock().unwrap_or_else(|e| e.into_inner()).elapsed();
                    if silent > local.ping * 2 {
                        return None;
                    }
                    out.send_timeout(Message::Ping(Default::default()), STALLED).await.ok()?;
                }
                () = out.closed() => return None,
            }
        }
    }
}

#[cfg(test)]
mod tests;
