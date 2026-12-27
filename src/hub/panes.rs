//! The coordinator's and the leads' panes as terminals on the board (#1397).
//!
//! What a multiplexer does for it is `mux/view.rs`: herdr's panes, the fleet's tmux ones and
//! Orca's terminals.
//!
//! The browser names an agent; the hub resolves it to a pane, only for the root coordinator and
//! the domain leads that are up, only on this machine. Nothing typed or shown is logged.

use std::collections::BTreeMap;
use std::path::PathBuf;
#[cfg(test)]
use std::process::Stdio;
use std::time::{Duration, Instant};

use axum::Json;
use axum::extract::ws::{CloseFrame, Message, WebSocket, WebSocketUpgrade, rejection};
use axum::extract::{ConnectInfo, Extension, Query, State as AxState};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use futures_util::{SinkExt, StreamExt};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};
use tokio::sync::{mpsc, watch};

use super::phones::Peer;
use super::{Scope, Shared, Tokens, error, operator_only, reject};
use crate::event::AgentState;
use crate::event::Level;
use crate::mux::ORCA_BIN;
use crate::mux::view::{Fit, Output, View, sessions};
use crate::program::Program;
use crate::remote_pane::{Muxes, OrcaPanes, find, tty_size};
use crate::state::State;

mod remote;
use remote::Offered;
pub(super) use remote::{Ping, Remote, control, host_view};

/// The WebSocket subprotocol of a pane. The token is offered beside it as `token.<hex>`: a
/// browser cannot set `Authorization` on a WebSocket, and a token never goes in a URL.
pub const PROTOCOL: &str = "agent-fleet.pane";
/// The most one message from the browser may carry, a paste included.
const MAX_INPUT: usize = 1 << 20;
/// How often an open pane is checked for a new size or a new occupant.
const CHECK: Duration = Duration::from_millis(if cfg!(test) { 50 } else { 1000 });
/// A browser that takes nothing for this long is gone.
const STALLED: Duration = Duration::from_secs(30);
/// The sizes `Fit to this screen` may ask for.
const COLS: std::ops::RangeInclusive<u16> = 20..=500;
const ROWS: std::ops::RangeInclusive<u16> = 5..=200;

/// What this hub's machine can show.
#[derive(Clone)]
pub struct Local {
    pub host: String,
    /// The herdr binary.
    pub herdr: String,
    /// The `orca` CLI.
    pub orca: String,
    /// Herdr App's Core socket, where the machine's fleet.toml names one.
    pub core_socket: Option<std::path::PathBuf>,
    /// The columns and rows of the terminal `shell_pid` runs on.
    pub size: fn(u32) -> Option<(u16, u16)>,
    /// How often a socket is pinged; one that answers two pings with nothing is ended.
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
            orca: std::env::var("AGENT_FLEET_ORCA").unwrap_or_else(|_| ORCA_BIN.into()),
            core_socket: None,
            size: tty_size,
            ping: Duration::from_secs(30),
        }
    }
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
    /// What Shift+Enter types for the program in it (`Program::newline`).
    #[serde(skip)]
    pub newline: Option<&'static str>,
    /// The paired phone that opened it; `None` on the board's own port.
    #[serde(skip)]
    pub peer: Option<Peer>,
}

/// The root coordinator, then the domain leads that are up, by declared role and never by name.
pub fn seats(state: &State) -> Vec<Seat> {
    state
        .board_seats()
        .into_iter()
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
                newline: a
                    .kind
                    .as_deref()
                    .and_then(Program::of)
                    .and_then(|p| p.newline),
                peer: None,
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

/// Where a seat's terminal is, or why the view has none. `fleet` is the instance whose tmux
/// server this hub may talk to.
async fn locate(
    local: &Local,
    fleet: Option<&str>,
    seat: &Seat,
    sessions: &Result<BTreeMap<String, PathBuf>, String>,
    orca: &OrcaPanes,
) -> Result<View, String> {
    if seat.host != local.host {
        let why = elsewhere(&seat.host);
        return Err(format!("{why}: {}", peek(&seat.agent)));
    }
    let pane = seat.pane.as_deref().ok_or("it has no pane")?;
    let (session, name) = session_and_name(&seat.agent).ok_or("its id names no session")?;
    let muxes = Muxes {
        herdr: &local.herdr,
        orca: &local.orca,
        fleet,
        app: local.core_socket.as_deref(),
    };
    find(&muxes, session, name, pane, sessions, orca).await
}

const PRICE: &str = "Turned on, whoever holds the hub's shared token or a paired phone sees the \
                     screens of that machine's coordinator and leads, with whatever stands on them.";

/// Why the view has no terminal of an agent of another machine (#2500), and what shows its screen.
fn elsewhere(host: &str) -> String {
    format!(
        "it runs on host {host}, another computer; this command there shows its screen, and only reads"
    )
}

/// The command for that machine, quoted: a person pastes it into a shell.
fn peek(agent: &str) -> String {
    format!("agent-fleet peek {}", crate::cmdline::sh_quote(agent))
}

fn seat_of(hub: &Shared, agent: &str) -> (Local, Option<String>, Option<Seat>) {
    let hub = hub.lock().unwrap();
    let seat = seats(&hub.state).into_iter().find(|s| s.agent == agent);
    (hub.local.clone(), hub.instance.clone(), seat)
}

/// `GET /board/panes`: who the view shows, and why one has no terminal.
pub(super) async fn get_panes(
    AxState(hub): AxState<Shared>,
    Extension(scope): Extension<Scope>,
) -> Response {
    if let Err(r) = operator_only(&scope) {
        return reject(r);
    }
    let (local, fleet, seats, table) = {
        let hub = hub.lock().unwrap();
        let seats = seats(&hub.state);
        let table = hub.pane_tokens.clone();
        (hub.local.clone(), hub.instance.clone(), seats, table)
    };
    // The file is read without the hub's lock.
    let named: Vec<bool> = seats
        .iter()
        .map(|s| (table.as_deref()).is_some_and(|t| Tokens::names_pane_host(t, &s.host)))
        .collect();
    let offered: Vec<Offered> = {
        let hub = hub.lock().unwrap();
        let of = |(s, named): (&Seat, &bool)| hub.remote.offered(&s.host, *named);
        seats.iter().zip(&named).map(of).collect()
    };
    let sessions = sessions(&local.herdr).await;
    let mut panes: Vec<Value> = Vec::with_capacity(seats.len());
    let orca = OrcaPanes::new();
    for (s, offered) in seats.iter().zip(offered) {
        let mut v = json!(s);
        if s.host == local.host {
            let found = locate(&local, fleet.as_deref(), s, &sessions, &orca).await;
            v["reason"] = json!(found.err());
        } else {
            v["remote"] = true.into();
            // Offered: it opens here, and there is nothing to run.
            v["reason"] = Value::Null;
            let peek = || {
                let command = peek(&s.agent);
                json!({ "says": "Shows its screen there, once", "machine": s.host, "command": command })
            };
            let [mint, mut on] = remote::commands(&s.host, fleet.as_deref());
            match offered {
                Offered::Now => {}
                Offered::Away => {
                    v["reason"] = json!(format!(
                        "host {} is not connected: its host is down, or reading was turned off there",
                        s.host
                    ));
                    on["says"] =
                        "If it was turned off: turns it on with the file carried there before"
                            .into();
                    v["commands"] = json!([peek(), on]);
                    v["price"] = PRICE.into();
                }
                Offered::Never => {
                    v["reason"] = json!(format!("it runs on host {}, another computer", s.host));
                    v["commands"] = json!([peek(), mint, on]);
                    v["price"] = PRICE.into();
                }
            }
        }
        panes.push(v);
    }
    Json(json!({ "panes": panes })).into_response()
}

#[derive(Deserialize)]
pub(super) struct PaneQuery {
    agent: String,
}

/// Only a page this hub served may open a pane: a browser names the page's origin, and another
/// site's cannot be made to match the hub's address.
pub(super) fn same_origin(headers: &HeaderMap) -> bool {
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
    open(hub, &q.agent, ws, None).await
}

/// The same on the phones' port: the Noise handshake said who this is, so no token is asked and
/// one offered is not read.
pub(super) async fn open_for_phone(
    AxState(hub): AxState<Shared>,
    ConnectInfo(peer): ConnectInfo<Peer>,
    Query(q): Query<PaneQuery>,
    headers: HeaderMap,
    ws: Result<WebSocketUpgrade, rejection::WebSocketUpgradeRejection>,
) -> Response {
    if !same_origin(&headers) {
        return error(StatusCode::FORBIDDEN, "not this hub's own page");
    }
    open(hub, &q.agent, ws, Some(peer)).await
}

async fn open(
    hub: Shared,
    agent: &str,
    ws: Result<WebSocketUpgrade, rejection::WebSocketUpgradeRejection>,
    peer: Option<Peer>,
) -> Response {
    let (local, fleet, Some(mut seat)) = seat_of(&hub, agent) else {
        return error(
            StatusCode::FORBIDDEN,
            "only the coordinator and the domain leads that are up can be opened",
        );
    };
    seat.peer = peer;
    if seat.host != local.host {
        return match ws {
            Ok(ws) => ws
                .protocols([PROTOCOL])
                .max_message_size(MAX_INPUT)
                .on_upgrade(move |socket| remote::view(socket, hub, seat, local.ping)),
            Err(e) => e.into_response(),
        };
    }
    let sessions = sessions(&local.herdr).await;
    let orca = OrcaPanes::new();
    let target = match locate(&local, fleet.as_deref(), &seat, &sessions, &orca).await {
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
    /// Bracketed when the program in the pane asked for bracketed paste.
    Paste {
        text: String,
    },
    /// An uploaded file (#1713), pasted as a terminal pastes a dropped one, with no Enter.
    File {
        file: String,
    },
    /// The composer's message (#1465): the text and the files as one bracketed paste, then
    /// Enter, typed only once the paste was written. One message, so a refused paste is never
    /// followed by an Enter.
    Send {
        text: String,
        #[serde(default)]
        files: Vec<String>,
        /// The person chose to send text to a pane that waits at a prompt.
        #[serde(default)]
        anyway: bool,
    },
    /// Encoded for the pane's cursor-key mode.
    Key {
        key: Arrow,
    },
    /// The recent output; `lines` asks for less than all of it, for a phone's Read.
    History {
        #[serde(default)]
        lines: Option<u32>,
    },
    /// Hold the pane at this size, which its own terminal shows too; only on a press.
    Fit {
        cols: u16,
        rows: u16,
    },
    Release,
    /// Answered at once with `probed`: the page asks whether this socket still reaches the hub.
    Probe,
}

/// One message and the page's number for it: `typed` and `refused` name it back.
#[derive(Deserialize)]
struct Sent {
    n: Option<u64>,
    #[serde(flatten)]
    input: Input,
}

impl Input {
    fn is_plain(&self) -> bool {
        matches!(self, Input::Text { text } if printable(text))
    }
}

fn printable(text: &str) -> bool {
    !text.chars().any(char::is_control)
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum Arrow {
    Up,
    Down,
    Left,
    Right,
}

impl Arrow {
    fn name(&self) -> &'static str {
        match self {
            Arrow::Up => "up",
            Arrow::Down => "down",
            Arrow::Left => "left",
            Arrow::Right => "right",
        }
    }
}

/// Why `seat` is no longer the one in its pane, if so.
fn replaced(hub: &Shared, seat: &Seat) -> Option<String> {
    match seat_of(hub, &seat.agent).2 {
        None => Some("the agent is down or no longer a lead".into()),
        Some(now) if now.pane != seat.pane || now.life != seat.life => {
            Some("the agent was replaced".into())
        }
        Some(_) => None,
    }
}

/// Refused unless the fold still has this agent in this pane and the multiplexer still sees it
/// running there: text must never reach a shell or a new occupant.
async fn still_there(hub: &Shared, seat: &Seat, target: &View) -> Result<(), String> {
    if let Some(why) = replaced(hub, seat) {
        return Err(why);
    }
    target
        .occupied(session_and_name(&seat.agent).map(|(_, n)| n))
        .await?;
    // Last, right before the write: what a removed phone sent may still wait in the hub.
    if seat.peer.as_ref().is_some_and(|p| !p.still_paired()) {
        return Err("this device was removed".into());
    }
    Ok(())
}

fn gone(why: &str) -> String {
    json!({ "type": "gone", "reason": why }).to_string()
}

fn refused(why: &str) -> String {
    json!({ "type": "refused", "reason": why }).to_string()
}

/// Everything numbered up to `n` is written to the pane, or was refused by a message before this one.
fn confirmed(n: u64) -> Message {
    Message::Text(json!({ "type": "typed", "n": n }).to_string().into())
}

/// Whether this socket holds the pane's size.
fn fitted(on: bool) -> String {
    json!({ "type": "fit", "on": on }).to_string()
}

/// What the input task passes on to the one that owns the pane's processes.
enum Size {
    Fit(u16, u16),
    Release,
}

async fn serve(socket: WebSocket, hub: Shared, local: Local, seat: Seat, target: View) {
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
    // Said before any frame, so the page hides what this pane cannot do.
    if target.only_reads() {
        let said = json!({ "type": "reads" }).to_string();
        let _ = out.send(Message::Text(said.into())).await;
    }
    // Before any frame: from a hub that says so, silence means the socket is dead, and the page
    // may offer its composer.
    for said in ["answers", "composes"] {
        if said == "composes" && !target.takes_typing() {
            continue;
        }
        let said = json!({ "type": said }).to_string();
        let _ = out.send(Message::Text(said.into())).await;
    }
    if let Some(text) = seat.newline {
        let said = json!({ "type": "newline", "text": text }).to_string();
        let _ = out.send(Message::Text(said.into())).await;
    }
    let heard = Arc::new(Mutex::new(Instant::now()));
    let (sizes, mut resize) = mpsc::channel(4);
    // The socket is read apart from the pane's calls, so a slow one does not hide a pong.
    let (typed, mut inputs) = mpsc::channel::<(Input, Option<u64>)>(1024);
    // Apart from the input task, so a probe's answer never waits for a pane call. Only the newest
    // waits: the page asks several at once and listens for the last one's number.
    let (probe, mut probes) = watch::channel(None);
    let prober = {
        let out = out.clone();
        async move {
            while probes.changed().await.is_ok() {
                let n = *probes.borrow_and_update();
                let said = json!({ "type": "probed", "n": n }).to_string();
                if out.send(Message::Text(said.into())).await.is_err() {
                    return;
                }
            }
        }
    };
    let reader = {
        let heard = heard.clone();
        async move {
            while let Some(Ok(message)) = stream.next().await {
                *heard.lock().unwrap_or_else(|e| e.into_inner()) = Instant::now();
                if let Message::Text(text) = message
                    && let Ok(Sent { n, input }) = serde_json::from_str(&text)
                {
                    if matches!(input, Input::Probe) {
                        let _ = probe.send(n);
                    } else if typed.send((input, n)).await.is_err() {
                        return;
                    }
                }
            }
        }
    };
    // One task types, one call at a time: the pane gets it in the order typed.
    let input = {
        let (hub, seat, target, out) = (hub.clone(), seat.clone(), target.clone(), out.clone());
        async move {
            let mut held = None;
            // The last number written and not yet said. It waits for room, never the typing.
            let mut unsaid = None;
            loop {
                let next = match held.take() {
                    Some(input) => Some(input),
                    None => loop {
                        tokio::select! {
                            room = out.reserve(), if unsaid.is_some() => {
                                let Ok(room) = room else { return };
                                if let Some(n) = unsaid.take() {
                                    room.send(confirmed(n));
                                }
                            }
                            input = inputs.recv() => break input,
                        }
                    },
                };
                let Some((mut input, mut n)) = next else {
                    return;
                };
                // A call can take 100 ms while panes render: what was typed meanwhile
                // goes as one write. Enter and every control key stay their own write, so a
                // program cannot read a burst ending in one as a paste.
                while input.is_plain() {
                    let Ok(more) = inputs.try_recv() else { break };
                    match (&mut input, more) {
                        (Input::Text { text }, (Input::Text { text: more }, last))
                            if printable(&more) =>
                        {
                            text.push_str(&more);
                            n = last;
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
                    other => match take(&hub, &seat, &target, other).await {
                        None => {
                            unsaid = n.or(unsaid);
                            if let Some(written) = unsaid
                                && let Ok(room) = out.try_reserve()
                            {
                                room.send(confirmed(written));
                                unsaid = None;
                            }
                            None
                        }
                        Some(answer) => Some(answer),
                    },
                };
                if let Some(mut answer) = answer {
                    // What was written before it is said first, so it does not cover this one.
                    if let Some(written) = unsaid.take()
                        && out.send(confirmed(written)).await.is_err()
                    {
                        return;
                    }
                    if let Some(n) = n
                        && let Ok(Value::Object(mut said)) = serde_json::from_str(&answer)
                    {
                        said.insert("n".into(), n.into());
                        answer = Value::Object(said).to_string();
                    }
                    if out.send(Message::Text(answer.into())).await.is_err() {
                        return;
                    }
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
        () = prober => {}
    }
    drop(out);
    let abort = writer.abort_handle();
    if tokio::time::timeout(STALLED, writer).await.is_err() {
        abort.abort();
    }
}

/// The path of an uploaded file as typed; `None` for a name the hub does not have. The pane is
/// on this machine, so the hub's own copy is the one it can open.
fn uploaded(hub: &Shared, file: &str) -> Option<String> {
    let dir = hub.lock().unwrap().files.clone()?;
    // The space keeps the next file, or the next word, apart.
    crate::files::here(&dir, file).then(|| format!("{} ", crate::files::dropped(&dir.join(file))))
}

/// The pane waits at a prompt, where a paste and an Enter would pick what is highlighted.
fn at_prompt() -> String {
    json!({ "type": "refused", "reason": "the agent waits at a prompt", "blocked": true })
        .to_string()
}

/// The composer's message as one paste: the words, then each file's path. A line ends as the
/// Enter key does, and no other control is let in, so nothing can end the bracket early.
fn message(hub: &Shared, text: &str, files: &[String]) -> Result<String, String> {
    let text = text.replace("\r\n", "\n");
    let text: String = text
        .chars()
        .filter_map(|c| match c {
            '\n' => Some('\r'),
            '\t' => Some(c),
            c => (!c.is_control()).then_some(c),
        })
        .collect();
    let mut out = text.trim().to_string();
    if !files.is_empty() {
        if !out.is_empty() {
            out.push('\r');
        }
        for file in files {
            out.push_str(&uploaded(hub, file).ok_or("the hub no longer has a file of it")?);
        }
    }
    if out.is_empty() {
        return Err("there is nothing to send".into());
    }
    Ok(out)
}

/// Whether the fold has the agent wait at a prompt.
fn is_blocked(hub: &Shared, seat: &Seat) -> bool {
    seat_of(hub, &seat.agent)
        .2
        .is_some_and(|s| s.state == AgentState::Blocked)
}

/// Pastes the message, then types Enter. Both are asked again between the two: an agent that left
/// after the paste must not leave an Enter to a shell, and a prompt that came up must not take it.
async fn compose(
    hub: &Shared,
    seat: &Seat,
    target: &View,
    text: &str,
    files: &[String],
    anyway: bool,
) -> Result<(), String> {
    still_there(hub, seat, target).await?;
    target.paste(&message(hub, text, files)?).await?;
    let entered = match still_there(hub, seat, target).await {
        Ok(()) if !anyway && is_blocked(hub, seat) => Err("the agent waits at a prompt".into()),
        Ok(()) => target.text("\r").await,
        Err(why) => Err(why),
    };
    entered.map_err(|why| format!("it was pasted into the pane, but Enter was not typed: {why}"))
}

/// One message from the browser, typed into the pane; `Some` is what to answer.
async fn take(hub: &Shared, seat: &Seat, target: &View, input: Input) -> Option<String> {
    let typed = match input {
        Input::History { lines } => {
            return Some(match target.history(lines).await {
                Ok(text) => json!({ "type": "history", "text": text }).to_string(),
                Err(why) => refused(&why),
            });
        }
        Input::Send {
            text,
            files,
            anyway,
        } => {
            // The page's state is seconds old: the hub asks its own, now.
            if !anyway && is_blocked(hub, seat) {
                return Some(at_prompt());
            }
            let sent = compose(hub, seat, target, &text, &files, anyway).await;
            return sent.err().map(|why| refused(&why));
        }
        // Sizes are the pane's processes' owner's, not typing.
        Input::Fit { .. } | Input::Release | Input::Probe => return None,
        typed => typed,
    };
    let sent = match still_there(hub, seat, target).await {
        Ok(()) => match typed {
            Input::Text { text } => target.text(&text).await,
            Input::Paste { text } => target.paste(&text).await,
            Input::File { file } => match uploaded(hub, &file) {
                Some(path) => target.paste(&path).await,
                None => Err("the hub no longer has that file".into()),
            },
            Input::Key { key } => target.key(key.name()).await,
            Input::Send { .. }
            | Input::History { .. }
            | Input::Fit { .. }
            | Input::Release
            | Input::Probe => Ok(()),
        },
        Err(why) => Err(why),
    };
    sent.err().map(|why| refused(&why))
}

/// The next line of a held size; never, when none is.
async fn fit_line(fit: &mut Option<Fit>) -> Option<String> {
    match fit {
        Some(held) => held.next_line().await,
        None => std::future::pending().await,
    }
}

/// Streams the pane until it or its occupant is gone (`Some` says which) or the browser is.
/// Its processes end with it: their stdin pipes are dropped on every way out.
async fn show(
    hub: &Shared,
    local: &Local,
    seat: &Seat,
    target: &View,
    out: &mpsc::Sender<Message>,
    resize: &mut mpsc::Receiver<Size>,
    heard: &Mutex<Instant>,
) -> Option<String> {
    let mut size = match target.size(local.size).await {
        Ok(s) => s,
        Err(why) => return Some(why),
    };
    let mut check = tokio::time::interval(CHECK);
    check.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut ping = tokio::time::interval_at((Instant::now() + local.ping).into(), local.ping);
    // Never two pings back to back: each has an interval to be answered.
    ping.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    // Only the pings sent count, so a slow start is not the browser's silence (#1564).
    let (mut pinged, mut unanswered) = (Instant::now(), 0);
    let mut fit: Option<Fit> = None;
    let send = async |text: String| {
        out.send_timeout(Message::Text(text.into()), STALLED)
            .await
            .ok()
    };
    loop {
        let Some(mut stream) = target.stream(size).await else {
            return Some("cannot stream the pane".into());
        };
        loop {
            tokio::select! {
                said = stream.next() => match said {
                    Output::Frame(frame) => send(frame).await?,
                    Output::Gone(why) => return Some(why),
                },
                line = fit_line(&mut fit) => {
                    // Its frames are not shown; its end is, with the multiplexer's reason.
                    let v: Value = line.as_deref()
                        .map(|l| serde_json::from_str(l).unwrap_or_default())
                        .unwrap_or_else(|| json!({ "type": "terminal.closed" }));
                    if v["type"] == "terminal.closed" {
                        fit = None;
                        send(fitted(false)).await?;
                        let why = v["reason"].as_str().unwrap_or("the pane was released");
                        send(refused(why)).await?;
                    }
                }
                Some(asked) = resize.recv() => match asked {
                    Size::Fit(cols, rows) if fit.is_none() => {
                        fit = target.fit((cols, rows)).await;
                        send(fitted(fit.is_some())).await?;
                    }
                    Size::Fit(..) => {}
                    Size::Release => {
                        fit = None;
                        send(fitted(false)).await?;
                    }
                },
                _ = check.tick() => {
                    if let Some(why) = replaced(hub, seat) {
                        return Some(why);
                    }
                    match target.size(local.size).await {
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
                    if *heard.lock().unwrap_or_else(|e| e.into_inner()) > pinged {
                        unanswered = 0;
                    }
                    if unanswered == 2 {
                        return None;
                    }
                    (pinged, unanswered) = (Instant::now(), unanswered + 1);
                    out.send_timeout(Message::Ping(Default::default()), STALLED).await.ok()?;
                }
                () = out.closed() => return None,
            }
        }
    }
}

#[cfg(test)]
mod tests;
