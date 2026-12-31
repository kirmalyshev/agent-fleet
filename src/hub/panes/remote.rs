//! A view of a pane on another machine (#2500). That machine's host holds one control socket
//! (`/host/panes`) and dials one more for each view (`/host/pane`); the hub copies between it
//! and the browser. One message is held at a time, so a slow reader slows its own stream alone.

use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade, rejection};
use axum::extract::{Extension, Query, State as AxState};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::sync::{mpsc, oneshot};

use super::{CHECK, STALLED, Seat, replaced};
use crate::cmdline::sh_quote;
use crate::hub::{Shared, Tokens, error};
use crate::pane_input::{Fate, Input, LATE_MS, Sent, refused, refused_keys};
use crate::pane_keeper::Says;
use crate::remote_pane::{MAX_MESSAGE, MAX_VIEWS, Open, gone};

/// How long a host has to dial the view's socket.
const ANSWER: Duration = Duration::from_secs(if cfg!(test) { 2 } else { 10 });
const NOT_BUILT: &str = "You cannot type there yet.";
/// How long after its socket went a host is expected back: the list sends nobody to turn it on.
const AWAY: Duration = Duration::from_secs(if cfg!(test) { 2 } else { 60 });

/// The hosts that are connected, and the views on their way or open.
#[derive(Default)]
pub(in crate::hub) struct Remote {
    hosts: BTreeMap<String, Control>,
    waiting: BTreeMap<String, Waiting>,
    views: BTreeMap<String, usize>,
    /// When a host's socket went.
    left: BTreeMap<String, Instant>,
    /// When this hub started: every host counts as just gone then.
    started: Option<Instant>,
    last: u64,
}

/// What the list says of a host's panes.
#[derive(Debug, PartialEq)]
pub(super) enum Offered {
    /// Connected, or expected back.
    Now,
    /// It has a pane token and has not been here for a while.
    Away,
    /// It has no pane token.
    Never,
}

struct Control {
    n: u64,
    open: mpsc::Sender<Open>,
}

struct Waiting {
    host: String,
    /// The host's socket, and the token it came with.
    socket: oneshot::Sender<(WebSocket, String)>,
}

impl Remote {
    pub(in crate::hub) fn start(&mut self) {
        self.started = Some(Instant::now());
    }

    #[cfg(test)]
    pub(super) fn has(&self, host: &str) -> bool {
        self.hosts.contains_key(host)
    }

    /// `named`: `pane-tokens` has a line for it.
    pub(super) fn offered(&self, host: &str, named: bool) -> Offered {
        let went = self.left.get(host).or(self.started.as_ref());
        if self.hosts.contains_key(host) || (named && went.is_some_and(|t| t.elapsed() < AWAY)) {
            Offered::Now
        } else if named {
            Offered::Away
        } else {
            Offered::Never
        }
    }
}

/// One view's place among its host's, given back however the view ends.
struct Place {
    hub: Shared,
    host: String,
    view: String,
}

impl Drop for Place {
    fn drop(&mut self) {
        let mut hub = self.hub.lock().unwrap_or_else(|e| e.into_inner());
        hub.remote.waiting.remove(&self.view);
        if let Some(n) = hub.remote.views.get_mut(&self.host) {
            *n -= 1;
        }
    }
}

/// Where a view is. A transition has no side effects.
#[derive(Debug, Clone, PartialEq)]
enum Stage {
    Asking,
    Live,
    Ended(End),
}

#[derive(Debug, Clone, PartialEq)]
enum End {
    /// The browser is gone, or its phone was removed.
    Browser,
    /// The host did not dial in time, or left while asked.
    NoAnswer,
    /// The host's socket or its pings stopped.
    Lost,
    /// The browser takes nothing.
    Stalled,
    /// What waiting does not mend.
    Final(String),
    /// The host said the end itself, and its words are passed on already.
    Said,
}

#[derive(Debug)]
enum Step {
    HostCame,
    End(End),
}

impl Stage {
    /// The one table (docs/STATE-MACHINES.md). `None`: not a move it lists.
    fn next(&self, step: Step) -> Option<Stage> {
        match (self, step) {
            (Stage::Asking, Step::HostCame) => Some(Stage::Live),
            (Stage::Asking, Step::End(End::Lost | End::Stalled | End::Said)) => None,
            (Stage::Live, Step::End(End::NoAnswer)) => None,
            (Stage::Asking | Stage::Live, Step::End(end)) => Some(Stage::Ended(end)),
            _ => None,
        }
    }
}

/// What the page is told of an end, if anything is left to tell.
fn said_of(end: &End, host: &str) -> Option<String> {
    match end {
        End::Browser | End::Said => None,
        End::NoAnswer => Some(gone(&format!("host {host} did not answer"), false)),
        End::Lost => Some(gone(
            &format!("the connection to host {host} was lost"),
            false,
        )),
        End::Stalled => Some(gone("this view took nothing for too long", false)),
        End::Final(why) => Some(gone(why, true)),
    }
}

/// The commands that turn reading on for `host`, one for each machine.
pub(super) fn commands(host: &str, instance: Option<&str>) -> [Value; 2] {
    let fleet = match instance {
        Some(i) if i != "default" => format!(" --instance {}", sh_quote(i)),
        _ => String::new(),
    };
    let file = "panes.token";
    [
        json!({
            "says": format!("To read it here: makes the file {file}"),
            "machine": "the hub's machine",
            "command": format!(
                "agent-fleet{fleet} mint-token {} --out {file}",
                sh_quote(&format!("panes:{host}"))
            ),
        }),
        json!({
            "says": format!("Carry {file} to {host} first, then"),
            "machine": host,
            "command": format!("agent-fleet{fleet} panes on {file}"),
        }),
    ]
}

fn not_connected(host: &str) -> String {
    format!(
        "it runs on host {host}, another computer, which does not offer its panes: it is turned \
         off there, its host is down, or its agent-fleet is older"
    )
}

/// The browser's side of a view of `seat`, from its upgrade on. Refusals are said as messages:
/// a page cannot read an HTTP refusal.
pub(super) async fn view(mut browser: WebSocket, hub: Shared, seat: Seat, ping: Duration) {
    let machine = json!({
        "type": "machine", "host": seat.host, "typing": false, "why": NOT_BUILT,
    });
    if say(&mut browser, machine.to_string()).await.is_none() {
        return;
    }
    if say(&mut browser, json!({ "type": "answers" }).to_string())
        .await
        .is_none()
    {
        return;
    }
    // A host that may offer and is not connected this moment comes back by itself: after a hub's
    // restart or a cut line. One with no token never does.
    let table = hub.lock().unwrap().pane_tokens.clone();
    let may = table.is_some_and(|t| Tokens::names_pane_host(&t, &seat.host));
    let asked = {
        let mut held = hub.lock().unwrap();
        let remote = &mut held.remote;
        match remote.hosts.get(&seat.host) {
            None if may => Err(gone(
                &format!("host {} is not connected now", seat.host),
                false,
            )),
            None => Err(gone(&not_connected(&seat.host), true)),
            Some(_) if remote.views.get(&seat.host) >= Some(&MAX_VIEWS) => Err(gone(
                &format!("{} already shows {MAX_VIEWS} views; close one", seat.host),
                false,
            )),
            Some(control) => {
                remote.last += 1;
                let view = remote.last.to_string();
                let open = Open {
                    view: view.clone(),
                    agent: seat.agent.clone(),
                    life: seat.life.clone(),
                };
                // Full or closed: the host takes nothing, and `ANSWER` says it.
                let _ = control.open.try_send(open);
                let (socket, came) = oneshot::channel();
                let host = seat.host.clone();
                remote
                    .waiting
                    .insert(view.clone(), Waiting { host, socket });
                *remote.views.entry(seat.host.clone()).or_default() += 1;
                Ok((view, came))
            }
        }
    };
    let (view, came) = match asked {
        Ok(a) => a,
        Err(said) => {
            let _ = say(&mut browser, said).await;
            return;
        }
    };
    let place = Place {
        hub: hub.clone(),
        host: seat.host.clone(),
        view,
    };
    let stage = Stage::Asking;
    let (stage, socket) = asking(&stage, &mut browser, came).await;
    let stage = match socket {
        Some((host, token)) => {
            let by = by(&seat);
            eprintln!("agent-fleet hub: {by} opened a view of {}", seat.agent);
            let stage = live(&stage, &mut browser, host, &token, &hub, &seat, ping).await;
            eprintln!("agent-fleet hub: the view of {} by {by} ended", seat.agent);
            stage
        }
        None => stage,
    };
    if let Stage::Ended(end) = &stage
        && let Some(said) = said_of(end, &seat.host)
    {
        let _ = say(&mut browser, said).await;
    }
    let _ = browser.send(Message::Close(None)).await;
    drop(place);
}

/// Who has a view, as the hub's log names them.
fn by(seat: &Seat) -> &'static str {
    match seat.peer {
        Some(_) => "a paired phone",
        None => "the board",
    }
}

async fn say(socket: &mut WebSocket, text: String) -> Option<()> {
    tokio::time::timeout(STALLED, socket.send(Message::Text(text.into())))
        .await
        .ok()?
        .ok()
}

/// A probe asks whether this socket still reaches the hub, which answers it itself.
fn probed(text: &str) -> Option<String> {
    let v: Value = serde_json::from_str(text).ok()?;
    (v["type"] == "probe").then(|| json!({ "type": "probed", "n": v["n"] }).to_string())
}

#[derive(Debug, PartialEq)]
enum Passed {
    Typed,
    Beat,
    Remembers,
    /// Of a page that gave its name.
    Named,
    Scrolled,
    Stale,
    Frame,
    Refused,
    Gone,
}

/// What a host's message is, when it is one the page may get: `typed` only of a host that types.
fn passed(text: &str, types: bool) -> Option<Passed> {
    #[derive(Deserialize)]
    struct Kind<'a> {
        r#type: &'a str,
    }
    match serde_json::from_str::<Kind>(text).ok()?.r#type {
        "typed" if types => Some(Passed::Typed),
        "beat" if types => Some(Passed::Beat),
        "remembers" if types => Some(Passed::Remembers),
        "named" | "last" if types => Some(Passed::Named),
        // Said to a reader too: what it sees is then not the pane's newest.
        "scrolled" => Some(Passed::Scrolled),
        "stale" => Some(Passed::Stale),
        "terminal.frame" => Some(Passed::Frame),
        "refused" => Some(Passed::Refused),
        "gone" => Some(Passed::Gone),
        _ => None,
    }
}

/// A host's first message on a view, when its owner lets one type there.
fn says_it_types(text: &str) -> bool {
    serde_json::from_str::<Value>(text).is_ok_and(|v| v["type"] == "typing" && v["on"] == true)
}

/// What opens the page's controls, said before the view's first frame.
fn typing_opens(seat: &Seat) -> Vec<String> {
    let mut said = vec![
        json!({ "type": "machine", "host": seat.host, "typing": true }),
        json!({ "type": "composes" }),
    ];
    if let Some(text) = seat.newline {
        said.push(json!({ "type": "newline", "text": text }));
    }
    said.iter().map(Value::to_string).collect()
}

/// What of the browser's goes to a host that types, built anew from what was understood: words,
/// keys and the composer's message. A file is a path on this machine, a size would be the
/// owner's terminal's, and history is not built. The host answers for what it gets, in order;
/// what the hub refuses carries no number, which would settle the ones still on their way.
fn forwarded(text: &str) -> Result<String, String> {
    let sent: Sent = serde_json::from_str(text).map_err(|_| "the hub does not know that")?;
    let why = match &sent.input {
        Input::Text { .. } | Input::Paste { .. } | Input::Key { .. } => None,
        Input::Send { files, .. } if files.is_empty() => None,
        Input::Send { .. } | Input::File { .. } => Some("no file can be sent there"),
        Input::History { .. } => Some("there is no history of a pane there"),
        Input::Fit { .. } | Input::Release => Some("a pane there cannot be resized"),
        Input::Probe => Some("the hub answers that itself"),
    };
    match why {
        Some(why) => Err(why.into()),
        None => serde_json::to_string(&sent).map_err(|e| e.to_string()),
    }
}

/// A page's name and what it heard, for a host that remembers. Who opened the page is this hub's
/// to say, or one phone could ask for the results of another.
fn page_word(text: &str, seat: &Seat) -> Option<String> {
    let mut said: Says = serde_json::from_str(text).ok()?;
    if let Says::Name { by, .. } = &mut said {
        *by = Some(match &seat.peer {
            Some(phone) => phone.mark(),
            None => "board".into(),
        });
    }
    serde_json::to_string(&said).ok()
}

/// What the hub does not pass on, of a page with a name: under its number, as the host never
/// hears of it and refuses what comes behind it until the page says that it knows.
fn refused_named(why: &str, text: &str) -> String {
    let n = serde_json::from_str::<Value>(text).map_or(Value::Null, |v| v["n"].clone());
    if n.is_null() {
        return refused(why);
    }
    let mut said = refused_keys(why, Fate::NotSent);
    (said["from"], said["n"]) = (n.clone(), n);
    said.to_string()
}

/// The host's beat as the page gets it: the hub adds nothing, renews nothing.
fn beat_of(text: &str) -> Option<String> {
    let at = serde_json::from_str::<Value>(text).ok()?["at"].as_u64()?;
    Some(json!({ "type": "beat", "at": at }).to_string())
}

/// Said at once while the host's beats stay away: it would only refuse it later, as too late.
fn stalled(text: &str) -> String {
    let n = serde_json::from_str::<Value>(text).map_or(Value::Null, |v| v["n"].clone());
    let mut said = refused_keys("the line to that computer is stalled", Fate::NotSent);
    if !n.is_null() {
        said["n"] = n;
    }
    said.to_string()
}

/// An input of the browser's for a host that does not type, refused under its number.
fn refusal(text: &str) -> Option<String> {
    let v: Value = serde_json::from_str(text).ok()?;
    let mut said = refused_keys("typing there is not built yet", Fate::NotSent);
    if !v["n"].is_null() {
        said["n"] = v["n"].clone();
    }
    Some(said.to_string())
}

async fn asking(
    stage: &Stage,
    browser: &mut WebSocket,
    mut came: oneshot::Receiver<(WebSocket, String)>,
) -> (Stage, Option<(WebSocket, String)>) {
    let limit = tokio::time::sleep(ANSWER);
    tokio::pin!(limit);
    let (step, socket) = loop {
        tokio::select! {
            socket = &mut came => break match socket {
                Ok(s) => (Step::HostCame, Some(s)),
                Err(_) => (Step::End(End::NoAnswer), None),
            },
            () = &mut limit => break (Step::End(End::NoAnswer), None),
            said = browser.recv() => match said {
                Some(Ok(Message::Text(text))) => {
                    // No host has said it types yet: input is refused, not dropped.
                    if let Some(answer) = probed(&text).or_else(|| refusal(&text))
                        && say(browser, answer).await.is_none()
                    {
                        break (Step::End(End::Browser), None);
                    }
                }
                Some(Ok(Message::Ping(_) | Message::Pong(_))) => {}
                _ => break (Step::End(End::Browser), None),
            },
        }
    };
    (stage.next(step).unwrap_or_else(|| stage.clone()), socket)
}

async fn live(
    stage: &Stage,
    browser: &mut WebSocket,
    mut host: WebSocket,
    token: &str,
    hub: &Shared,
    seat: &Seat,
    ping: Duration,
) -> Stage {
    let tokens = hub.lock().unwrap().pane_tokens.clone();
    let taken_away = || {
        let held = tokens.as_deref().and_then(|t| Tokens::pane_host(t, token));
        (held.as_deref() != Some(seat.host.as_str()))
            .then(|| End::Final("that host's pane token was taken away".into()))
    };
    // Why nothing more may pass between this browser and that pane.
    let over = || {
        if let Some(why) = replaced(hub, seat) {
            return Some(End::Final(why));
        }
        if seat.peer.as_ref().is_some_and(|p| !p.still_paired()) {
            return Some(End::Browser);
        }
        taken_away()
    };
    // The host says that it types first or never: the page decides its look before a frame.
    let (mut first, mut types, mut typed) = (true, false, false);
    // It keeps what became of a page's inputs, and this page gave it a name.
    let (mut remembers, mut named) = (false, false);
    // When the host's newest beat came.
    let mut beaten: Option<Instant> = None;
    let mut check = tokio::time::interval(CHECK);
    let mut beat = tokio::time::interval_at((Instant::now() + ping).into(), ping);
    // Pings sent and not yet followed by anything heard: the browser's, then the host's.
    let (mut browser_quiet, mut host_quiet) = (0, 0);
    let end = loop {
        tokio::select! {
            said = host.recv() => match said {
                Some(Ok(Message::Text(text))) => {
                    host_quiet = 0;
                    if std::mem::take(&mut first) && says_it_types(&text) {
                        types = true;
                        let mut stalled = false;
                        for said in typing_opens(seat) {
                            stalled = stalled || say(browser, said).await.is_none();
                        }
                        if stalled {
                            break End::Stalled;
                        }
                        continue;
                    }
                    // Nothing else of a host reaches the page: not a word that would have it
                    // offer typing, from whoever holds that host's token.
                    let Some(kind) = passed(&text, types) else { continue };
                    remembers |= kind == Passed::Remembers;
                    let mut said = text.as_str().to_string();
                    if kind == Passed::Beat {
                        // The host's number and no other word; one without a number is none.
                        let Some(beat) = beat_of(&text) else { continue };
                        (said, beaten) = (beat, Some(Instant::now()));
                    }
                    if say(browser, said).await.is_none() {
                        break End::Stalled;
                    }
                    if kind == Passed::Gone {
                        break End::Said;
                    }
                }
                Some(Ok(Message::Ping(_) | Message::Pong(_))) => host_quiet = 0,
                _ => break End::Lost,
            },
            said = browser.recv() => match said {
                Some(Ok(Message::Text(text))) => {
                    browser_quiet = 0;
                    let answer = match probed(&text) {
                        Some(answer) => Some(answer),
                        // No keystroke leaves the hub for a host that does not type.
                        None if !types => refusal(&text),
                        None if remembers && let Some(word) = page_word(&text, seat) => {
                            if let Some(end) = over() {
                                break end;
                            }
                            named = true;
                            if say(&mut host, word).await.is_none() {
                                break End::Lost;
                            }
                            None
                        }
                        // The host judges the age of what a page with a name typed.
                        None if !named && beaten.is_none_or(|at| {
                            at.elapsed() > Duration::from_millis(LATE_MS)
                        }) => Some(stalled(&text)),
                        None => match forwarded(&text) {
                            Ok(input) => {
                                if let Some(end) = over() {
                                    break end;
                                }
                                // Who, once a view; never what.
                                if !std::mem::replace(&mut typed, true) {
                                    let by = by(seat);
                                    eprintln!("agent-fleet hub: {by} typed into {}", seat.agent);
                                }
                                if say(&mut host, input).await.is_none() {
                                    break End::Lost;
                                }
                                None
                            }
                            Err(why) if named => Some(refused_named(&why, &text)),
                            Err(why) => Some(refused(&why)),
                        },
                    };
                    if let Some(answer) = answer
                        && say(browser, answer).await.is_none()
                    {
                        break End::Browser;
                    }
                }
                Some(Ok(Message::Ping(_) | Message::Pong(_))) => browser_quiet = 0,
                _ => break End::Browser,
            },
            _ = check.tick() => {
                if let Some(end) = over() {
                    break end;
                }
            }
            _ = beat.tick() => {
                if browser_quiet == 2 {
                    break End::Browser;
                }
                if host_quiet == 2 {
                    break End::Lost;
                }
                (browser_quiet, host_quiet) = (browser_quiet + 1, host_quiet + 1);
                let empty = || Message::Ping(Default::default());
                let _ = tokio::time::timeout(STALLED, browser.send(empty())).await;
                let _ = tokio::time::timeout(STALLED, host.send(empty())).await;
            }
        }
    };
    stage.next(Step::End(end)).unwrap_or_else(|| stage.clone())
}

/// The host a request's bearer is a pane token of, and the token.
fn host_of(hub: &Shared, headers: &HeaderMap) -> Option<(String, String)> {
    let token = headers
        .get(header::AUTHORIZATION)?
        .to_str()
        .ok()?
        .strip_prefix("Bearer ")?;
    let table = hub.lock().unwrap().pane_tokens.clone()?;
    Some((Tokens::pane_host(&table, token)?, token.to_string()))
}

fn refuse() -> Response {
    error(StatusCode::UNAUTHORIZED, "missing or wrong pane token")
}

/// `GET /host/panes`: the control socket of one host. A newer one of the same host replaces it.
pub(in crate::hub) async fn control(
    AxState(hub): AxState<Shared>,
    Extension(ping): Extension<Ping>,
    headers: HeaderMap,
    ws: Result<WebSocketUpgrade, rejection::WebSocketUpgradeRejection>,
) -> Response {
    let Some((host, token)) = host_of(&hub, &headers) else {
        return refuse();
    };
    match ws {
        Ok(ws) => ws
            .max_message_size(1024)
            .on_upgrade(move |socket| controlled(socket, hub, host, token, ping.0)),
        Err(e) => e.into_response(),
    }
}

/// How often a host's sockets are pinged.
#[derive(Clone, Copy)]
pub(in crate::hub) struct Ping(pub(in crate::hub) Duration);

async fn controlled(
    mut socket: WebSocket,
    hub: Shared,
    host: String,
    token: String,
    ping: Duration,
) {
    let (open, mut opens) = mpsc::channel(MAX_VIEWS);
    let (n, table) = {
        let mut held = hub.lock().unwrap();
        held.remote.last += 1;
        let n = held.remote.last;
        held.remote.hosts.insert(host.clone(), Control { n, open });
        (n, held.pane_tokens.clone())
    };
    eprintln!("agent-fleet hub: host {host} offers its panes");
    let mut check = tokio::time::interval(CHECK);
    let mut beat = tokio::time::interval_at((Instant::now() + ping).into(), ping);
    let mut quiet = 0;
    loop {
        tokio::select! {
            asked = opens.recv() => {
                let Some(asked) = asked else { break };
                let Ok(text) = serde_json::to_string(&asked) else { break };
                if say(&mut socket, text).await.is_none() {
                    break;
                }
            }
            said = socket.recv() => match said {
                Some(Ok(Message::Ping(_) | Message::Pong(_) | Message::Text(_))) => quiet = 0,
                _ => break,
            },
            _ = check.tick() => {
                let held = table.as_deref().and_then(|t| Tokens::pane_host(t, &token));
                if held.as_deref() != Some(host.as_str()) {
                    break;
                }
            }
            _ = beat.tick() => {
                if quiet == 2 {
                    break;
                }
                quiet += 1;
                let empty = Message::Ping(Default::default());
                let _ = tokio::time::timeout(STALLED, socket.send(empty)).await;
            }
        }
    }
    let mut held = hub.lock().unwrap();
    if held.remote.hosts.get(&host).is_some_and(|c| c.n == n) {
        held.remote.hosts.remove(&host);
        held.remote.left.insert(host.clone(), Instant::now());
        // Their views hear at once that no socket will come.
        held.remote.waiting.retain(|_, w| w.host != host);
        eprintln!("agent-fleet hub: host {host} offers its panes no more");
    }
}

#[derive(Deserialize)]
pub(in crate::hub) struct ViewQuery {
    view: String,
}

/// `GET /host/pane?view=<id>`: the host's end of one view it was asked for.
pub(in crate::hub) async fn host_view(
    AxState(hub): AxState<Shared>,
    Query(q): Query<ViewQuery>,
    headers: HeaderMap,
    ws: Result<WebSocketUpgrade, rejection::WebSocketUpgradeRejection>,
) -> Response {
    let Some((host, token)) = host_of(&hub, &headers) else {
        return refuse();
    };
    let ws = match ws {
        Ok(ws) => ws,
        Err(e) => return e.into_response(),
    };
    let waiting = {
        let mut held = hub.lock().unwrap();
        match held.remote.waiting.get(&q.view) {
            Some(w) if w.host == host => held.remote.waiting.remove(&q.view),
            _ => None,
        }
    };
    let Some(waiting) = waiting else {
        return error(StatusCode::NOT_FOUND, "no view waits for that");
    };
    ws.max_message_size(MAX_MESSAGE).on_upgrade(move |socket| {
        let _ = waiting.socket.send((socket, token));
        std::future::ready(())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_view_moves_only_as_the_table_says() {
        let ends = [
            End::Browser,
            End::NoAnswer,
            End::Lost,
            End::Stalled,
            End::Final("why".into()),
            End::Said,
        ];
        let stages = [Stage::Asking, Stage::Live]
            .into_iter()
            .chain(ends.iter().cloned().map(Stage::Ended));
        let mut moves = Vec::new();
        for from in stages {
            let steps = std::iter::once(Step::HostCame).chain(ends.iter().cloned().map(Step::End));
            for step in steps {
                let said = format!("{from:?} {step:?}");
                if from.next(step).is_some() {
                    moves.push(said);
                }
            }
        }
        let legal = [
            "Asking HostCame",
            "Asking End(Browser)",
            "Asking End(NoAnswer)",
            "Asking End(Final(\"why\"))",
            "Live End(Browser)",
            "Live End(Lost)",
            "Live End(Stalled)",
            "Live End(Final(\"why\"))",
            "Live End(Said)",
        ];
        assert_eq!(moves, legal);
    }

    #[test]
    fn a_beat_is_passed_as_its_number_alone() {
        let said = beat_of(r#"{"type":"beat","at":7,"typing":true}"#).unwrap();
        let said: Value = serde_json::from_str(&said).unwrap();
        assert_eq!(said, json!({"type": "beat", "at": 7}));
        for none in [r#"{"type":"beat"}"#, r#"{"type":"beat","at":"7"}"#] {
            assert_eq!(beat_of(none), None, "{none}");
        }
    }

    #[test]
    fn a_hosts_name_is_quoted_in_what_a_person_pastes() {
        let [mint, on] = commands("x;rm -rf ~", Some("a b"));
        let mint = mint["command"].as_str().unwrap();
        assert!(mint.contains("'panes:x;rm -rf ~'"), "{mint}");
        assert!(mint.contains("--instance 'a b'"), "{mint}");
        let on = on["command"].as_str().unwrap();
        assert!(on.contains("--instance 'a b'"), "{on}");
    }

    #[test]
    fn only_frames_refusals_and_the_end_pass_from_a_host() {
        for said in [
            r#"{"type":"machine","host":"far","typing":true}"#,
            r#"{"type":"composes"}"#,
            r#"{"type":"history","text":"x"}"#,
            "not json",
        ] {
            assert_eq!(passed(said, true), None, "{said}");
        }
        let typed = r#"{"type":"typed","n":1}"#;
        assert_eq!(passed(typed, false), None);
        assert_eq!(passed(typed, true), Some(Passed::Typed));
        let scrolled = r#"{"type":"scrolled","back":true}"#;
        let beat = r#"{"type":"beat","at":1}"#;
        assert_eq!(passed(beat, false), None);
        assert_eq!(passed(beat, true), Some(Passed::Beat));
        for types in [false, true] {
            assert_eq!(passed(scrolled, types), Some(Passed::Scrolled));
        }
        assert_eq!(
            passed(r#"{"type":"gone","reason":"x"}"#, false),
            Some(Passed::Gone)
        );
        let frame = r#"{"type":"terminal.frame","bytes":""}"#;
        assert_eq!(passed(frame, false), Some(Passed::Frame));
    }

    #[test]
    fn only_words_keys_and_the_composers_message_go_to_a_host() {
        for said in [
            r#"{"type":"text","text":"a","n":1,"beat":7}"#,
            r#"{"type":"paste","text":"a\nb","n":2}"#,
            r#"{"type":"key","key":"up","n":3}"#,
            r#"{"type":"send","text":"a","files":[],"anyway":false,"n":4}"#,
        ] {
            let got: Value = serde_json::from_str(&forwarded(said).unwrap()).unwrap();
            assert_eq!(got, serde_json::from_str::<Value>(said).unwrap());
        }
        for said in [
            r#"{"type":"send","text":"a","files":["f"],"n":1}"#,
            r#"{"type":"file","file":"f"}"#,
            r#"{"type":"history"}"#,
            r#"{"type":"fit","cols":80,"rows":24}"#,
            r#"{"type":"release"}"#,
            r#"{"type":"typing","on":true}"#,
            "not json",
        ] {
            assert!(forwarded(said).is_err(), "{said}");
        }
    }

    #[test]
    fn only_a_final_end_says_so() {
        let said = |e: End| said_of(&e, "far").map(|s| s.contains(r#""final":true"#));
        assert_eq!(said(End::NoAnswer), Some(false));
        assert_eq!(said(End::Lost), Some(false));
        assert_eq!(said(End::Stalled), Some(false));
        assert_eq!(
            said(End::Final("the agent was replaced".into())),
            Some(true)
        );
        assert_eq!(said(End::Browser), None);
        assert_eq!(said(End::Said), None);
    }
}
