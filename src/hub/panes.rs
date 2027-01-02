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
use crate::mux::view::{AGAIN, Checks, Fault, Fit, Output, Proof, View, answered, sessions};
use crate::pane_failures::Failures;
use crate::pane_input::{
    self, Gate, Held, Input, Sent, Timely, Took, Typist, beat, refused, wall_ms,
};
use crate::pane_keeper::{self, Joined, Names, Owner, Real, Says, Start, Word, said_to};
use crate::program::Program;
use crate::remote_pane::{Muxes, OrcaPanes, WHO_READS, find, tty_size};
use crate::state::State;

mod remote;
use remote::Offered;
pub(super) use remote::{Ping, Remote, control, host_view};

/// By who opened the page: a paired phone, or the board.
pub(super) type PageNames = Names<Option<Peer>>;

/// The WebSocket subprotocol of a pane. The token is offered beside it as `token.<hex>`: a
/// browser cannot set `Authorization` on a WebSocket, and a token never goes in a URL.
pub const PROTOCOL: &str = "agent-fleet.pane";
/// The most one message from the browser may carry, a paste included.
const MAX_INPUT: usize = 1 << 20;
/// How often an open pane is checked for a new size or a new occupant.
const CHECK: Duration = Duration::from_millis(if cfg!(test) { 50 } else { 1000 });
/// How often a view is told the hub's clock, for what is typed to come back with.
const BEAT: Duration = Duration::from_secs(1);
/// How long a page that gives its name waits for the check of the pane.
const ASKED: Duration = Duration::from_millis(500);
/// A browser that takes nothing for this long is gone.
const STALLED: Duration = Duration::from_secs(30);
/// The sizes `Fit to this screen` may ask for.
const COLS: std::ops::RangeInclusive<u16> = 20..=500;
const ROWS: std::ops::RangeInclusive<u16> = 5..=200;

/// What this hub's machine can show.
#[derive(Clone)]
pub struct Local {
    pub host: String,
    /// The data dir, where a host of this computer says its name.
    pub data: Option<PathBuf>,
    /// The herdr binary.
    pub herdr: String,
    /// The `orca` CLI.
    pub orca: String,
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
            data: None,
            herdr: std::env::var("AGENT_FLEET_HERDR").unwrap_or_else(|_| "herdr".into()),
            orca: std::env::var("AGENT_FLEET_ORCA").unwrap_or_else(|_| ORCA_BIN.into()),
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

/// Whether agents of `host` run on the hub's own computer: under the hub's name, or under the
/// one a host running here gives (#2500).
pub(super) fn is_here(local: &Local, host: &str) -> bool {
    host == local.host
        || (local.data.as_deref())
            .and_then(crate::fleet_config::host_here)
            .is_some_and(|here| here == host)
}

/// Asked again of an open view, which must not outlive the host it was opened for.
fn no_longer_here(hub: &Shared, seat: &Seat) -> Option<String> {
    let local = hub.lock().unwrap_or_else(|e| e.into_inner()).local.clone();
    (!is_here(&local, &seat.host)).then(|| elsewhere(&seat.host))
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
    if !is_here(local, &seat.host) {
        let why = elsewhere(&seat.host);
        return Err(format!("{why}: {}", peek(&seat.agent)));
    }
    let pane = seat.pane.as_deref().ok_or("it has no pane")?;
    let (session, name) = session_and_name(&seat.agent).ok_or("its id names no session")?;
    let muxes = Muxes {
        herdr: &local.herdr,
        orca: &local.orca,
        fleet,
    };
    find(&muxes, session, name, pane, sessions, orca).await
}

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
        if is_here(&local, &s.host) {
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
                    v["price"] = WHO_READS.into();
                }
                Offered::Never => {
                    v["reason"] = json!(format!("it runs on host {}, another computer", s.host));
                    v["commands"] = json!([peek(), mint, on]);
                    v["price"] = WHO_READS.into();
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
    /// The life the page was opened for (#2879). A page from before says none.
    life: Option<String>,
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

/// `GET /board/pane?agent=<id>&life=<its life>`, upgraded to a WebSocket. Outside the bearer middleware.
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
    open(hub, &q, ws, None).await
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
    open(hub, &q, ws, Some(peer)).await
}

async fn open(
    hub: Shared,
    q: &PaneQuery,
    ws: Result<WebSocketUpgrade, rejection::WebSocketUpgradeRejection>,
    peer: Option<Peer>,
) -> Response {
    let (local, fleet, Some(mut seat)) = seat_of(&hub, &q.agent) else {
        return error(
            StatusCode::FORBIDDEN,
            "only the coordinator and the domain leads that are up can be opened",
        );
    };
    // The page may hold what was typed for the one before, and sends it to whoever is here.
    if q.life.as_ref().is_some_and(|life| *life != seat.life) {
        return match ws {
            Ok(ws) => ws.protocols([PROTOCOL]).on_upgrade(another_life),
            Err(e) => e.into_response(),
        };
    }
    seat.peer = peer;
    if !is_here(&local, &seat.host) {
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

/// Said as a message: a page cannot read an HTTP refusal, and would ask again.
async fn another_life(mut socket: WebSocket) {
    let said = crate::remote_pane::gone(REPLACED, true);
    for message in [Message::Text(said.into()), Message::Close(None)] {
        let _ = tokio::time::timeout(STALLED, socket.send(message)).await;
    }
}

const REPLACED: &str = "the agent was replaced";

/// Why `seat` is no longer the one in its pane, if so.
fn replaced(hub: &Shared, seat: &Seat) -> Option<String> {
    match seat_of(hub, &seat.agent).2 {
        None => Some("the agent is down or no longer a lead".into()),
        Some(now) if now.pane != seat.pane || now.life != seat.life => Some(REPLACED.into()),
        Some(_) => None,
    }
}

/// Refused unless the fold still has this agent in this pane and the multiplexer still sees it
/// running there: text must never reach a shell or a new occupant. Else whether the multiplexer
/// says that it asks something.
async fn still_there(hub: &Shared, seat: &Seat, target: &View) -> Result<bool, Fault> {
    if let Some(why) = replaced(hub, seat).or_else(|| no_longer_here(hub, seat)) {
        return Err(why.into());
    }
    let says = target
        .occupied(session_and_name(&seat.agent).map(|(_, n)| n))
        .await?;
    // Last, right before the write: what a removed phone sent may still wait in the hub.
    if seat.peer.as_ref().is_some_and(|p| !p.still_paired()) {
        return Err("this device was removed".into());
    }
    Ok(says)
}

fn gone(why: &str) -> String {
    json!({ "type": "gone", "reason": why }).to_string()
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

/// What ends the socket of a page that gave its name, once its reader is gone.
struct Socketed {
    line: u64,
    words: mpsc::Sender<Word>,
    open: Arc<()>,
}

impl Socketed {
    fn of(page: &Joined) -> Socketed {
        Socketed {
            line: page.line,
            words: page.words.clone(),
            open: page.open.clone(),
        }
    }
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
    // The last one: what is typed may be sent again under the page's name.
    for said in ["answers", "composes", "remembers"] {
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
    let (typed, inputs) = mpsc::channel::<Sent>(1024);
    let named: Arc<Mutex<Option<Socketed>>> = Arc::default();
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
    // Apart from the pane's calls, so a slow one does not age what is typed (#2632).
    let beats = {
        let out = out.clone();
        async move {
            let mut tick = tokio::time::interval(BEAT);
            tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            loop {
                tick.tick().await;
                if out.send(Message::Text(beat().into())).await.is_err() {
                    return;
                }
            }
        }
    };
    let reader = {
        let heard = heard.clone();
        let (hub, seat, target, out) = (hub.clone(), seat.clone(), target.clone(), out.clone());
        let named = named.clone();
        async move {
            let mut page: Option<Joined> = None;
            'read: loop {
                let message = tokio::select! {
                    message = stream.next() => message,
                    said = said_to(&mut page) => match said {
                        Some(text) => match out.send(Message::Text(text.into())).await {
                            Ok(()) => continue,
                            Err(_) => break 'read,
                        },
                        None => break 'read,
                    },
                };
                let Some(Ok(message)) = message else {
                    break 'read;
                };
                *heard.lock().unwrap_or_else(|e| e.into_inner()) = Instant::now();
                let Message::Text(text) = message else {
                    continue;
                };
                let Ok(sent @ Sent { .. }) = serde_json::from_str::<Sent>(&text) else {
                    let went = match serde_json::from_str::<Says>(&text) {
                        Ok(Says::Name {
                            name,
                            sent,
                            ended,
                            beat,
                            after,
                            ..
                        }) if page.is_none() => {
                            if is_ending(&hub) {
                                break 'read;
                            }
                            // Now, before the check of the pane: that is no part of its way.
                            let start = Start::now(sent, ended, beat, after);
                            page = join(&hub, &seat, &target, name, start).await;
                            // It may have begun to end meanwhile.
                            if page.is_none() && is_ending(&hub) {
                                break 'read;
                            }
                            *named.lock().unwrap_or_else(|e| e.into_inner()) =
                                page.as_ref().map(Socketed::of);
                            let said = pane_keeper::named(page.as_ref());
                            out.send(Message::Text(said.to_string().into()))
                                .await
                                .is_ok()
                        }
                        Ok(Says::Heard { n }) => match &page {
                            Some(page) => {
                                let line = page.line;
                                page.say(Word::Heard { line, n }).await.is_ok()
                            }
                            None => true,
                        },
                        _ => true,
                    };
                    if went {
                        continue;
                    }
                    break 'read;
                };
                if matches!(sent.input, Input::Probe) {
                    let _ = probe.send(sent.n);
                    continue;
                }
                let went = match &page {
                    Some(page) if sent.input.is_typed() => page.input(sent).await.is_ok(),
                    _ => typed.send(sent).await.is_ok(),
                };
                if !went {
                    break 'read;
                }
            }
            let Some(page) = page.as_mut().filter(|p| p.words.is_closed()) else {
                return;
            };
            // The hub ends. An input that came in just now must not cost the page the last word.
            while let Some(text) = page.said.recv().await {
                if out.send(Message::Text(text.into())).await.is_err() {
                    return;
                }
            }
            let _ = out.send(Message::Close(None)).await;
            // To the page's own close: what is left unread could take the last word with it.
            let read = async { while let Some(Ok(_)) = stream.next().await {} };
            let _ = tokio::time::timeout(pane_keeper::LAST, read).await;
        }
    };
    let typist = Own {
        pane: Pane::new(&hub, &seat, &target),
        sizes,
    };
    let input = pane_input::type_in(typist, inputs, out.clone());
    tokio::select! {
        why = show(&hub, &local, &seat, &target, &out, &mut resize, &heard) => {
            if let Some(why) = why {
                let _ = out.send_timeout(Message::Text(gone(&why).into()), STALLED).await;
            }
        }
        () = reader => {}
        () = input => {}
        () = prober => {}
        () = beats => {}
    }
    drop(out);
    let page = named.lock().unwrap_or_else(|e| e.into_inner()).take();
    // Held to the end of this function: until all is written.
    let mut _open = None;
    if let Some(Socketed { line, words, open }) = page {
        _open = Some(open);
        let removed = seat.peer.as_ref().is_some_and(|p| !p.still_paired());
        let stop = match removed {
            true => Some("this device was removed".to_string()),
            false => replaced(&hub, &seat),
        };
        // First: the call under way ends, and no name leads back to it.
        if let Some(why) = stop {
            let _ = words.send(Word::Stop { why }).await;
        }
        let _ = words.send(Word::Closed { line }).await;
    }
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

/// Since when the fold has the agent wait at a prompt.
fn asks_since(hub: &Shared, agent: &str) -> Option<u64> {
    let hub = hub.lock().unwrap_or_else(|e| e.into_inner());
    let agent = hub.state.agents.get(agent)?;
    (agent.state == AgentState::Blocked).then(|| agent.since.timestamp_millis().max(0) as u64)
}

/// Whether the hub ends: a page gives its name to the next one.
fn is_ending(hub: &Shared) -> bool {
    let hub = hub.lock().unwrap_or_else(|e| e.into_inner());
    hub.pane_names.ends.is_ending()
}

/// The writer of the page `name`, and this socket as its newest. `None`: it types without.
async fn join(
    hub: &Shared,
    seat: &Seat,
    target: &View,
    name: String,
    start: Start,
) -> Option<Joined> {
    // So that the terminal is known: a name is of one. A multiplexer that is away now is no
    // reason to refuse the page its name: that is when keys wait.
    let asked = tokio::time::timeout(ASKED, still_there(hub, seat, target)).await;
    if let Ok(Err(fault)) = asked
        && fault.proof == Proof::Refused
    {
        return None;
    }
    let owner = Owner {
        name,
        opener: seat.peer.clone(),
        agent: seat.agent.clone(),
        life: seat.life.clone(),
        target: target.clone(),
    };
    let hand = Real::new(Pane::new(hub, seat, target), target);
    let mut hub = hub.lock().unwrap_or_else(|e| e.into_inner());
    hub.pane_names.join(owner, start, hand)
}

/// One of this machine's own panes, and what each write into it asks first.
struct Pane {
    failures: Failures,
    hub: Shared,
    seat: Seat,
    target: View,
}

impl Pane {
    fn new(hub: &Shared, seat: &Seat, target: &View) -> Pane {
        Pane {
            failures: Failures::new("hub", &seat.agent),
            hub: hub.clone(),
            seat: seat.clone(),
            target: target.clone(),
        }
    }
}

/// What a view of one types with.
struct Own {
    pane: Pane,
    sizes: mpsc::Sender<Size>,
}

impl Gate for Pane {
    async fn may(&self) -> Result<bool, Fault> {
        still_there(&self.hub, &self.seat, &self.target).await
    }

    fn asks_since(&self) -> Option<u64> {
        asks_since(&self.hub, &self.seat.agent)
    }

    fn file(&self, file: &str) -> Option<String> {
        uploaded(&self.hub, file)
    }

    fn failures(&self) -> &Failures {
        &self.failures
    }
}

impl Typist for Own {
    async fn take(&self, input: Input, beat: Option<u64>, held: &Held) -> Took {
        match input {
            Input::History { lines } => Took::Answer(match self.pane.target.history(lines).await {
                Ok((text, none_above)) => {
                    let mut said = json!({ "type": "history", "text": text });
                    // Said only when known, so the page says nothing of it else.
                    if none_above {
                        said["none_above"] = true.into();
                    }
                    said.to_string()
                }
                Err(why) => refused(&why),
            }),
            // Sizes are the pane's processes' owner's, not typing.
            Input::Release => {
                let _ = self.sizes.send(Size::Release).await;
                Took::Quiet
            }
            Input::Fit { cols, rows } => match self.pane.may().await {
                Ok(_) => {
                    let cols = cols.clamp(*COLS.start(), *COLS.end());
                    let rows = rows.clamp(*ROWS.start(), *ROWS.end());
                    let _ = self.sizes.send(Size::Fit(cols, rows)).await;
                    Took::Quiet
                }
                Err(fault) => Took::Answer(refused(&fault.why)),
            },
            Input::Probe => Took::Quiet,
            typed => {
                let timely = Timely {
                    gate: &self.pane,
                    beat,
                    // A tab opened by a build before the beats sends none, and must not go
                    // dumb (#2632). It can be `false` once no such tab is left: a release
                    // after the one that brought the beats.
                    may_lack: true,
                    clock: wall_ms,
                };
                pane_input::write(&timely, &self.pane.target, typed, held).await
            }
        }
    }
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
    let mut checks = Checks::default();
    let mut size = loop {
        let asked = Instant::now();
        match checks.heard(asked, target.size(local.size).await) {
            Ok(Some(size)) => break size,
            Ok(None) => tokio::time::sleep(AGAIN).await,
            Err(why) => return Some(why),
        }
    };
    let look = async |wait: Duration| {
        tokio::time::sleep(wait).await;
        target.size(local.size).await
    };
    // The check under way, apart from the frames: a slow one holds none back.
    let mut asking = None;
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
    // What the page was last told of a pane scrolled back in its multiplexer.
    let mut said_back = false;
    let tell_back = async |said: &mut bool| {
        if let Some(word) = target.back_word(said) {
            send(word).await?;
        }
        Some(())
    };
    tell_back(&mut said_back).await?;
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
                    if let Some(why) = replaced(hub, seat).or_else(|| no_longer_here(hub, seat)) {
                        return Some(why);
                    }
                    let (asked, _) = asking.get_or_insert_with(|| {
                        (Instant::now(), Box::pin(look(Duration::ZERO)))
                    });
                    if let Some(word) = checks.word(Some(*asked)) {
                        send(word).await?;
                    }
                }
                (asked, got) = answered(&mut asking) => {
                    asking = None;
                    let now = match checks.heard(asked, got) {
                        Ok(now) => now,
                        Err(why) => return Some(why),
                    };
                    if now.is_none() {
                        asking = Some((Instant::now(), Box::pin(look(AGAIN))));
                    }
                    if let Some(word) = checks.word(None) {
                        send(word).await?;
                    }
                    tell_back(&mut said_back).await?;
                    if let Some(now) = now.filter(|now| *now != size) {
                        size = now;
                        break;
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
