//! This machine's panes, read on the hub's board (#2500), when its owner turned it on in
//! `panes.toml`. The host dials the hub with a pane token, proves seat, life and pane itself from
//! its own fold and its own multiplexer, and sends the screen.
//!
//! It types only where the owner turned typing on too, and asks that at each write, of its own
//! files, fold and multiplexer: what the hub or the page says of it counts for nothing.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::Result;
use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use tokio::net::TcpStream;
use tokio::sync::mpsc;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::protocol::WebSocketConfig;
use tokio_tungstenite::tungstenite::{Error, Message, http};
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream};

use super::Host;
use crate::event::AgentState;
use crate::mux::view::{AGAIN, Checks, Fault, Output, View, answered, sessions};
use crate::pane_failures::Failures;
use crate::pane_input::{
    self, Fate, Gate, Held, Input, Sent, Timely, Took, Typist, beat, refused_keys, wall_ms,
};
use crate::pane_keeper::{self, Joined, Names, Owner, Real, Says, Start, Word, said_to};
use crate::remote_pane::{
    self, CONNECTED, LINK, MAX_MESSAGE, MAX_VIEWS, Muxes, Open, OrcaPanes, gone,
};

type Socket = WebSocketStream<MaybeTlsStream<TcpStream>>;

/// How often the setting is read and the pane looked at.
const CHECK: Duration = Duration::from_secs(1);
/// The hub pings every 30 s: a line this long silent is dead.
const SILENT: Duration = Duration::from_secs(75);
/// A socket that takes nothing for this long is gone.
const STALLED: Duration = Duration::from_secs(30);
/// An older hub has no such address.
const NO_SUCH_HUB: Duration = Duration::from_secs(300);
const RETRY_MAX: Duration = Duration::from_secs(30);

/// What the loop and its views work with.
#[derive(Clone)]
struct Offer {
    host: Arc<Host>,
    instance: String,
    config_dir: PathBuf,
    /// The pages that gave their name, by the token of the hub and by who opened them there: the
    /// hub may restart, and this machine still knows what it typed (#2879).
    names: Arc<Mutex<Names<(String, String)>>>,
}

/// The token to connect with, while the owner lets the panes be read.
fn allowed(config_dir: &Path) -> Option<String> {
    matches!(remote_pane::reading(config_dir), Ok(true))
        .then(|| remote_pane::token(config_dir))
        .flatten()
}

/// Run beside the host's own loops, never among them: this view is optional, and its end must
/// not end spawns, doorbells or presence.
pub(crate) async fn serve(host: Arc<Host>, instance: String) {
    let data_dir = host.cfg.data_dir.clone();
    contained(&data_dir, offer(host, instance)).await
}

/// Runs `it` apart, and says once if it stops.
async fn contained(data_dir: &Path, it: impl Future<Output = ()> + Send + 'static) {
    if let Err(e) = tokio::spawn(it).await {
        note(
            data_dir,
            &format!("stopped until the host restarts: {e}"),
            &mut String::new(),
        );
    }
}

/// Never ends. Without a config dir there is nothing that could turn it on.
async fn offer(host: Arc<Host>, instance: String) {
    let Some(config_dir) = host.cfg.config_dir.clone() else {
        return std::future::pending().await;
    };
    let offer = Offer {
        host,
        instance,
        config_dir,
        names: Arc::default(),
    };
    (offer.names.lock().unwrap_or_else(|e| e.into_inner()).ends).are_mine();
    let data_dir = offer.host.cfg.data_dir.clone();
    let mut wait = Duration::from_secs(2);
    let mut said = String::new();
    // One host of this config folder offers: two with one token would replace each other.
    let mut only = None;
    loop {
        let Some(token) = allowed(&offer.config_dir) else {
            note(&data_dir, "off", &mut said);
            tokio::time::sleep(CHECK).await;
            continue;
        };
        if only.is_none() {
            match claim(&offer.config_dir) {
                Ok(held) => only = Some(held),
                Err(why) => {
                    // Hosts of one machine share `panes-link`: the one that offers writes it,
                    // so this one says its wait there only where nothing else is said.
                    let link = std::fs::read_to_string(data_dir.join(LINK));
                    if why != ANOTHER || link.map_or(true, |l| l == "off") {
                        note(&data_dir, &why, &mut said);
                    }
                    tokio::time::sleep(CHECK).await;
                    continue;
                }
            }
        }
        let (why, pause) = match connect(&offer, "/host/panes", &token).await {
            Ok(socket) => {
                note(&data_dir, CONNECTED, &mut said);
                wait = Duration::from_secs(2);
                hold(&offer, socket, &token).await;
                ("the connection to the hub ended".to_string(), wait)
            }
            Err(Error::Http(r)) if r.status() == http::StatusCode::NOT_FOUND => (
                "the hub's agent-fleet is older than this".to_string(),
                NO_SUCH_HUB,
            ),
            Err(Error::Http(r)) if r.status() == http::StatusCode::UNAUTHORIZED => {
                wait = RETRY_MAX;
                (
                    "the hub refused the pane token, or its agent-fleet is older than this"
                        .to_string(),
                    wait,
                )
            }
            Err(e) => {
                let pause = wait;
                wait = (wait * 2).min(RETRY_MAX);
                (format!("cannot reach the hub: {e}"), pause)
            }
        };
        // A change of the setting or of the token ends the pause.
        let was = allowed(&offer.config_dir);
        if was.is_some() {
            note(&data_dir, &why, &mut said);
            let until = tokio::time::Instant::now() + pause;
            while tokio::time::Instant::now() < until && allowed(&offer.config_dir) == was {
                tokio::time::sleep(CHECK).await;
            }
        }
    }
}

const ANOTHER: &str = "another host of this machine shows its panes";

/// The one place among the hosts of this config folder, or why this one does not have it.
fn claim(config_dir: &Path) -> Result<crate::lock::Held, String> {
    match crate::lock::try_lock(&config_dir.join("panes.lock")) {
        Ok(Some(held)) => Ok(held),
        Ok(None) => Err(ANOTHER.into()),
        Err(e) => Err(format!("cannot take the panes lock: {e:#}")),
    }
}

/// Writes how the link stands for `doctor`, and says a change once in the log.
fn note(data_dir: &Path, how: &str, said: &mut String) {
    if said != how {
        let file = data_dir.join(LINK);
        if how != "off" || file.exists() {
            let _ = std::fs::write(&file, how);
        }
        if how != "off" {
            eprintln!("agent-fleet host: panes for the board: {how}");
        }
        *said = how.to_string();
    }
}

async fn connect(offer: &Offer, path: &str, token: &str) -> Result<Socket, Error> {
    let hub = offer.host.client.hub_url().await;
    dial(&format!("{}{path}", hub.replacen("http", "ws", 1)), token).await
}

/// A socket of this host's. No proxy of the environment is used.
async fn dial(url: &str, token: &str) -> Result<Socket, Error> {
    let mut request = url.into_client_request()?;
    let bearer = http::HeaderValue::from_str(&format!("Bearer {token}"))
        .map_err(|e| Error::Io(std::io::Error::other(e)))?;
    request
        .headers_mut()
        .insert(http::header::AUTHORIZATION, bearer);
    let config = WebSocketConfig::default().max_message_size(Some(MAX_MESSAGE));
    let dial = tokio_tungstenite::connect_async_with_config(request, Some(config), true);
    let (socket, _) = tokio::time::timeout(Duration::from_secs(10), dial)
        .await
        .map_err(|_| Error::Io(std::io::ErrorKind::TimedOut.into()))??;
    Ok(socket)
}

/// The control socket's life. Its views end with it: dropping the set ends them.
async fn hold(offer: &Offer, mut control: Socket, token: &str) {
    let mut views = tokio::task::JoinSet::new();
    let mut check = tokio::time::interval(CHECK);
    let mut heard = tokio::time::Instant::now();
    loop {
        tokio::select! {
            said = control.next() => {
                heard = tokio::time::Instant::now();
                match said {
                    Some(Ok(Message::Text(text))) => {
                        while views.try_join_next().is_some() {}
                        if let Ok(open) = serde_json::from_str::<Open>(&text)
                            && views.len() < MAX_VIEWS
                        {
                            views.spawn(view(offer.clone(), open, token.to_string()));
                        }
                    }
                    Some(Ok(_)) => {}
                    Some(Err(_)) | None => break,
                }
            }
            _ = check.tick() => {
                // Turned off, or another token: the views end now, and say so.
                if allowed(&offer.config_dir).as_deref() != Some(token) {
                    let _ = control.close(None).await;
                    while views.join_next().await.is_some() {}
                    break;
                }
                if heard.elapsed() > SILENT {
                    break;
                }
                // Reads what the socket owes the hub's pings.
                let _ = control.flush().await;
            }
        }
    }
}

/// The pane `open` asks for, proved: a seat of the board on this machine, the same life, and a
/// multiplexer that still has this agent in its pane.
async fn prove(offer: &Offer, open: &Open) -> Result<(View, String), String> {
    let view = offer
        .host
        .view()
        .map_err(|_| "this machine cannot read its fleet".to_string())?;
    let state = &view.state;
    if !state.board_seats().contains(&open.agent.as_str()) {
        return Err("it is not the coordinator or a lead that is up".into());
    }
    let agent = state.agents.get(&open.agent).ok_or("no such agent here")?;
    if agent.host != offer.host.cfg.host {
        return Err("it is not an agent of this machine".into());
    }
    if agent.life != open.life {
        return Err("the agent was replaced".into());
    }
    let pane = agent.pane.clone().ok_or("it has no pane")?;
    let (_, session) =
        crate::agent_id::agent_place(&open.agent).ok_or("its id names no session")?;
    let name = crate::agent_id::short(&open.agent);
    let herdr = std::env::var("AGENT_FLEET_HERDR").unwrap_or_else(|_| "herdr".into());
    let orca = std::env::var("AGENT_FLEET_ORCA").unwrap_or_else(|_| crate::mux::ORCA_BIN.into());
    let muxes = Muxes {
        herdr: &herdr,
        orca: &orca,
        fleet: Some(&offer.instance),
    };
    let sessions = sessions(&herdr).await;
    let target =
        remote_pane::find(&muxes, session, name, &pane, &sessions, &OrcaPanes::new()).await?;
    target.occupied(Some(name)).await?;
    Ok((target, name.to_string()))
}

async fn send(socket: &mut Socket, text: String) -> Option<()> {
    tokio::time::timeout(STALLED, socket.send(Message::Text(text.into())))
        .await
        .ok()?
        .ok()
}

/// The typing of one view. Dropped with it, and what still waits to be typed with it: nothing
/// is written after its view ended.
/// A page that gave its name has a writer that outlives its view: what the page sends again must
/// not be typed twice.
struct Typing {
    inputs: mpsc::Sender<Sent>,
    answers: mpsc::Receiver<String>,
    _task: tokio::task::JoinSet<()>,
    page: Option<Joined>,
    pane: Pane,
    /// Whether the log has said that somebody types.
    said: bool,
}

impl Typing {
    fn new(offer: &Offer, open: &Open, token: &str, target: &View, name: &str) -> Self {
        let (inputs, queued) = mpsc::channel(1024);
        let (out, answers) = mpsc::channel(16);
        let pane = Pane {
            failures: Failures::new("host", &open.agent),
            offer: offer.clone(),
            agent: open.agent.clone(),
            life: open.life.clone(),
            token: token.to_string(),
            target: target.clone(),
            name: name.to_string(),
        };
        let mut task = tokio::task::JoinSet::new();
        task.spawn(pane_input::type_in(pane.again(), queued, out));
        Self {
            inputs,
            answers,
            _task: task,
            page: None,
            pane,
            said: false,
        }
    }

    /// `Err`: the view ends, rather than leave an input out.
    async fn input(&mut self, text: &str) -> Result<Option<String>, String> {
        let Ok(sent) = serde_json::from_str::<Sent>(text) else {
            return self.page_word(text).await;
        };
        // For the machine's owner: who types is never unseen, and what is typed never logged.
        if !std::mem::replace(&mut self.said, true) {
            eprintln!(
                "agent-fleet host: {} is typed into from the board",
                self.pane.agent
            );
        }
        let went = match &self.page {
            Some(page) if sent.input.is_typed() => page.input(sent).await,
            _ => self.inputs.try_send(sent).map_err(|_| ()),
        };
        match went {
            Ok(()) => Ok(None),
            Err(()) => Err("it was typed faster than the pane takes it".into()),
        }
    }

    /// `Ok`: what to answer, if anything.
    async fn page_word(&mut self, text: &str) -> Result<Option<String>, String> {
        match serde_json::from_str::<Says>(text) {
            Ok(Says::Name {
                name,
                sent,
                ended,
                beat,
                after,
                by: Some(by),
            }) if self.page.is_none() => {
                let pane = &self.pane;
                let owner = Owner {
                    name,
                    opener: (pane.token.clone(), by),
                    agent: pane.agent.clone(),
                    life: pane.life.clone(),
                    target: pane.target.clone(),
                };
                let hand = Real::new(pane.again(), &pane.target);
                let mut names = pane.offer.names.lock().unwrap_or_else(|e| e.into_inner());
                if names.ends.is_ending() {
                    return Err("its host starts again".into());
                }
                self.page = names.join(owner, Start::now(sent, ended, beat, after), hand);
                Ok(Some(pane_keeper::named(self.page.as_ref())))
            }
            Ok(Says::Heard { n }) => {
                if let Some(page) = &self.page {
                    let line = page.line;
                    let went = page.say(Word::Heard { line, n }).await;
                    went.map_err(|()| "the page's writer ended".to_string())?;
                }
                Ok(None)
            }
            _ => Ok(None),
        }
    }

    /// The view is over; `Some` when the host is too, held until the socket is closed. Where nothing may be typed any more, no name leads back.
    async fn end(mut self, socket: &mut Socket) -> Option<Arc<()>> {
        let mut page = self.page.take()?;
        // The last word of a host that ends.
        while let Ok(said) = page.said.try_recv() {
            if send(socket, said).await.is_none() {
                break;
            }
        }
        if let Some(why) = self.pane.ended() {
            let _ = page.say(Word::Stop { why }).await;
        }
        let line = page.line;
        let is_last = page.words.is_closed();
        let _ = page.say(Word::Closed { line }).await;
        is_last.then_some(page.open)
    }
}

/// The pane a view types into, and what each write asks first.
struct Pane {
    failures: Failures,
    offer: Offer,
    agent: String,
    life: String,
    token: String,
    target: View,
    name: String,
}

impl Pane {
    /// The same, for another task.
    fn again(&self) -> Pane {
        Pane {
            failures: Failures::new("host", &self.agent),
            offer: self.offer.clone(),
            agent: self.agent.clone(),
            life: self.life.clone(),
            token: self.token.clone(),
            target: self.target.clone(),
            name: self.name.clone(),
        }
    }

    /// Why nothing is typed there ever again under this name, if so.
    fn ended(&self) -> Option<String> {
        let dir = &self.offer.config_dir;
        if !remote_pane::typing(dir) || allowed(dir).as_deref() != Some(&self.token) {
            return Some("its owner turned typing off".into());
        }
        // One that cannot be read now may be the next moment.
        let view = self.offer.host.view().ok()?;
        let same = view.state.board_seats().contains(&self.agent.as_str())
            && (view.state.agents.get(&self.agent)).is_some_and(|a| a.life == self.life);
        (!same).then(|| "the agent is down or was replaced".into())
    }
}

impl Gate for Pane {
    async fn may(&self) -> Result<bool, Fault> {
        if let Some(why) = self.ended() {
            return Err(why.into());
        }
        let read = self.offer.host.view();
        read.map_err(|_| "this machine cannot read its fleet".to_string())?;
        // Last, right before the write: text must never reach a shell or a new occupant.
        self.target.occupied(Some(&self.name)).await
    }

    fn asks_since(&self) -> Option<u64> {
        let view = self.offer.host.view().ok()?;
        let agent = view.state.agents.get(&self.agent)?;
        (agent.state == AgentState::Blocked).then(|| agent.since.timestamp_millis().max(0) as u64)
    }

    /// A file's path is the hub's machine's: none is here.
    fn file(&self, _: &str) -> Option<String> {
        None
    }

    fn failures(&self) -> &Failures {
        &self.failures
    }
}

impl Typist for Pane {
    /// Words, keys and the composer's message: whatever else arrives is refused here too.
    async fn take(&self, input: Input, beat: Option<u64>, held: &Held) -> Took {
        match input {
            Input::Text { .. } | Input::Paste { .. } | Input::Key { .. } => {}
            Input::Send { ref files, .. } if files.is_empty() => {}
            Input::Probe => return Took::Quiet,
            Input::Send { .. }
            | Input::File { .. }
            | Input::History { .. }
            | Input::Fit { .. }
            | Input::Release => {
                let said = refused_keys("that is not done there", Fate::NotSent);
                return Took::Answer(said.to_string());
            }
        }
        let timely = Timely {
            gate: self,
            beat,
            may_lack: false,
            clock: wall_ms,
        };
        pane_input::write(&timely, &self.target, input, held).await
    }
}

/// What this side answers to the browser's words on a view that does not type.
fn refusal(text: &str) -> Option<String> {
    let v: Value = serde_json::from_str(text).ok()?;
    let mut said = refused_keys("typing is not turned on there", Fate::NotSent);
    if !v["n"].is_null() {
        said["n"] = v["n"].clone();
    }
    Some(said.to_string())
}

async fn view(offer: Offer, open: Open, token: String) {
    let path = format!("/host/pane?view={}", open.view);
    let Ok(mut socket) = connect(&offer, &path, &token).await else {
        return;
    };
    let (target, name) = match prove(&offer, &open).await {
        Ok(found) => found,
        Err(why) => {
            let _ = send(&mut socket, gone(&why, true)).await;
            let _ = socket.close(None).await;
            return;
        }
    };
    // For the machine's owner: nobody watches unseen.
    eprintln!(
        "agent-fleet host: a view of {} opened on the board",
        open.agent
    );
    let types = remote_pane::typing(&offer.config_dir);
    let mut typing = types.then(|| Typing::new(&offer, &open, &token, &target, &name));
    // Before any frame: the hub takes it as the view's first word or not at all.
    if types {
        let said = json!({ "type": "typing", "on": true }).to_string();
        // An older hub passes the second one over.
        let remembers = json!({ "type": "remembers" }).to_string();
        for said in [said, remembers, beat()] {
            if send(&mut socket, said).await.is_none() {
                return;
            }
        }
    }
    let end = show(
        &offer,
        &open,
        &token,
        &target,
        &name,
        &mut socket,
        &mut typing,
    )
    .await;
    let last = match typing {
        Some(typing) => typing.end(&mut socket).await,
        None => None,
    };
    if let Some((why, is_final)) = end {
        let _ = send(&mut socket, gone(&why, is_final)).await;
    }
    let _ = socket.close(None).await;
    if last.is_some() {
        // To the hub's own close: what is left unread could take the last word with it.
        let read = async { while let Some(Ok(_)) = socket.next().await {} };
        let _ = tokio::time::timeout(pane_keeper::LAST, read).await;
    }
    eprintln!("agent-fleet host: the view of {} ended", open.agent);
}

/// What the typing says next; never, for a view that does not type. Cancel safe.
async fn told(typing: &mut Option<Typing>) -> Option<String> {
    let Some(typing) = typing else {
        return std::future::pending().await;
    };
    tokio::select! {
        said = typing.answers.recv() => said,
        said = said_to(&mut typing.page) => said,
    }
}

/// Sends the screen until the pane, the permission or the line ends; `Some` is what to say.
async fn show(
    offer: &Offer,
    open: &Open,
    token: &str,
    target: &View,
    name: &str,
    socket: &mut Socket,
    typing: &mut Option<Typing>,
) -> Option<(String, bool)> {
    let types = typing.is_some();
    let mut checks = Checks::default();
    let mut size = loop {
        let asked = Instant::now();
        match checks.heard(asked, target.size(remote_pane::tty_size).await) {
            Ok(Some(size)) => break size,
            Ok(None) => tokio::time::sleep(AGAIN).await,
            Err(why) => return Some((why, true)),
        }
    };
    let look = async |wait: Duration| {
        tokio::time::sleep(wait).await;
        target.occupied(Some(name)).await?;
        target.size(remote_pane::tty_size).await
    };
    // The check under way. Frames wait for it; the line and the typing's answers do not.
    let mut asking = None;
    let mut unproved = false;
    let mut check = tokio::time::interval(CHECK);
    check.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut heard = tokio::time::Instant::now();
    // What the page was last told of a pane scrolled back in its multiplexer.
    let mut said_back = false;
    if let Some(word) = target.back_word(&mut said_back) {
        send(socket, word).await?;
    }
    loop {
        let Some(mut stream) = target.stream(size).await else {
            return Some(("cannot stream the pane".into(), true));
        };
        loop {
            tokio::select! {
                // First, so that after a send that waited it is asked before the next frame.
                biased;
                _ = check.tick() => {
                    if allowed(&offer.config_dir).as_deref() != Some(token) {
                        return Some(("its owner turned it off".into(), true));
                    }
                    // Not final: the page comes back and finds the pane as it now is.
                    if remote_pane::typing(&offer.config_dir) != types {
                        let how = if types { "off" } else { "on" };
                        return Some((format!("its owner turned typing {how}"), false));
                    }
                    if heard.elapsed() > SILENT {
                        return None;
                    }
                    let _ = socket.flush().await;
                    if types {
                        send(socket, beat()).await?;
                    }
                    let replaced = offer.host.view().ok().is_some_and(|v| {
                        !v.state.board_seats().contains(&open.agent.as_str())
                            || v.state.agents.get(&open.agent).is_none_or(|a| a.life != open.life)
                    });
                    if replaced {
                        return Some(("the agent is down or was replaced".into(), true));
                    }
                    let (asked, _) =
                        asking.get_or_insert_with(|| (Instant::now(), Box::pin(look(Duration::ZERO))));
                    if let Some(word) = checks.word(Some(*asked)) {
                        send(socket, word).await?;
                    }
                }
                (asked, got) = answered(&mut asking) => {
                    asking = None;
                    let now = match checks.heard(asked, got) {
                        Ok(now) => now,
                        Err(why) => return Some((why, true)),
                    };
                    if now.is_none() {
                        unproved = true;
                        asking = Some((Instant::now(), Box::pin(look(AGAIN))));
                    }
                    if let Some(word) = checks.word(None) {
                        send(socket, word).await?;
                    }
                    if let Some(word) = target.back_word(&mut said_back) {
                        send(socket, word).await?;
                    }
                    if let Some(now) = now.filter(|now| unproved || *now != size) {
                        // After a gap in the proof the screen begins anew: what it showed
                        // meanwhile, of whoever it was, is dropped with the old stream.
                        unproved = false;
                        size = now;
                        break;
                    }
                }
                said = told(typing) => match said {
                    Some(said) => send(socket, said).await?,
                    // A newer view of the page took over, or more waits than is kept for one.
                    None => return None,
                },
                // Only what a check has just proved leaves this machine: none under way, none failed.
                said = stream.next(), if asking.is_none() => match said {
                    Output::Frame(frame) => send(socket, frame).await?,
                    Output::Gone(why) => return Some((why, true)),
                },
                said = socket.next() => {
                    heard = tokio::time::Instant::now();
                    match said {
                        Some(Ok(Message::Text(text))) => match typing.as_mut() {
                            None => {
                                if let Some(refused) = refusal(&text) {
                                    send(socket, refused).await?;
                                }
                            }
                            Some(typing) => {
                                match typing.input(&text).await {
                                    Ok(Some(answer)) => send(socket, answer).await?,
                                    Ok(None) => {}
                                    Err(why) => return Some((why, false)),
                                }
                            }
                        },
                        Some(Ok(Message::Close(_))) | Some(Err(_)) | None => return None,
                        Some(Ok(_)) => {}
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_panic_of_the_view_is_said_and_goes_no_further() {
        let dir = tempfile::tempdir().unwrap();
        contained(dir.path(), async { panic!("a fault of the view") }).await;
        let said = std::fs::read_to_string(dir.path().join(LINK)).unwrap();
        assert!(
            said.starts_with("stopped until the host restarts"),
            "{said}"
        );
    }

    #[test]
    fn a_lock_that_cannot_be_made_is_not_another_host() {
        let dir = tempfile::tempdir().unwrap();
        let held = claim(dir.path()).unwrap();
        assert_eq!(claim(dir.path()).err().unwrap(), ANOTHER);
        drop(held);
        // A file where the folder would be.
        std::fs::write(dir.path().join("file"), "").unwrap();
        let why = claim(&dir.path().join("file")).err().unwrap();
        assert!(why.starts_with("cannot take the panes lock"), "{why}");
    }

    #[test]
    fn the_link_is_written_again_after_off_and_on() {
        let dir = tempfile::tempdir().unwrap();
        let mut said = String::new();
        for how in [CONNECTED, "off", CONNECTED] {
            note(dir.path(), how, &mut said);
            assert_eq!(std::fs::read_to_string(dir.path().join(LINK)).unwrap(), how);
        }
    }

    /// By hand, for a hub behind `https`: `AGENT_FLEET_WSS_URL=wss://… cargo test
    /// dials_over_tls -- --ignored --nocapture`.
    #[tokio::test]
    #[ignore = "needs a TLS server to dial"]
    async fn dials_over_tls() {
        let url = std::env::var("AGENT_FLEET_WSS_URL").unwrap();
        match dial(&url, "not-a-token").await {
            Ok(_) => println!("dialled: a socket"),
            Err(e) => println!("dialled: {e}"),
        }
    }

    #[test]
    fn every_input_is_refused_under_its_number() {
        for input in [
            r#"{"type":"text","text":"rm","n":3}"#,
            r#"{"type":"paste","text":"x","n":3}"#,
            r#"{"type":"key","key":"up","n":3}"#,
            r#"{"type":"send","text":"x","n":3}"#,
            r#"{"type":"fit","cols":80,"rows":24,"n":3}"#,
        ] {
            let said = refusal(input).unwrap();
            assert!(said.contains(r#""type":"refused""#), "{said}");
            assert!(said.contains(r#""n":3"#), "{said}");
        }
    }

    /// #2500: a pane scrolled back in herdr is said so to a page that only reads, and no more
    /// is done to it; a write brings it to its end first.
    #[tokio::test]
    async fn a_scrolled_pane_is_said_to_a_reader_and_brought_down_only_by_a_write() {
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
        let dir = tempfile::tempdir().unwrap();
        let sock = dir.path().join("herdr.sock");
        let listener = tokio::net::UnixListener::bind(&sock).unwrap();
        let calls = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
        let seen = calls.clone();
        tokio::spawn(async move {
            loop {
                let (conn, _) = listener.accept().await.unwrap();
                let (read, mut write) = conn.into_split();
                let mut line = String::new();
                BufReader::new(read).read_line(&mut line).await.unwrap();
                let request: Value = serde_json::from_str(&line).unwrap();
                let method = request["method"].as_str().unwrap().to_string();
                let result = match method.as_str() {
                    "pane.get" => json!({"pane": {"scroll": {"offset_from_bottom": 7}}}),
                    _ => json!({}),
                };
                seen.lock().unwrap().push(method);
                let answer = format!("{}\n", json!({"result": result}));
                write.write_all(answer.as_bytes()).await.unwrap();
            }
        });
        let view = View::herdr("herdr", &sock, "s", "w1:p1");
        // No process to read a size off: the scroll is asked all the same.
        let _ = view.size(|_| None).await;
        let mut said = false;
        let word = view.back_word(&mut said).unwrap();
        assert_eq!(
            serde_json::from_str::<Value>(&word).unwrap(),
            json!({"type": "scrolled", "back": true})
        );
        assert_eq!(view.back_word(&mut said), None, "said once");
        assert!(!calls.lock().unwrap().iter().any(|m| m == "pane.scroll"));
        // The typing task writes through a clone.
        view.clone().text("x").await.unwrap();
        let calls = calls.lock().unwrap();
        let at = |m: &str| calls.iter().position(|c| c == m);
        assert!(
            at("pane.scroll").unwrap() < calls.len() - 1,
            "scrolled first: {calls:?}"
        );
        assert!(!view.scrolled_back());
    }

    #[test]
    fn typing_is_on_only_by_its_own_word_beside_read() {
        let dir = tempfile::tempdir().unwrap();
        let typing = || remote_pane::typing(dir.path());
        let write = |text: &str| {
            std::fs::write(dir.path().join(remote_pane::SETTING), text).unwrap();
        };
        assert!(!typing(), "off by default");
        assert!(
            remote_pane::turn_typing(dir.path(), true).is_err(),
            "reading first"
        );
        let from = dir.path().join("given");
        std::fs::write(&from, "abc\n").unwrap();
        remote_pane::turn(dir.path(), Some(&from)).unwrap();
        assert!(!typing(), "reading does not type");
        remote_pane::turn_typing(dir.path(), true).unwrap();
        assert!(typing());
        remote_pane::turn_typing(dir.path(), false).unwrap();
        assert!(!typing());
        assert_eq!(allowed(dir.path()).as_deref(), Some("abc"), "it reads on");
        for text in [
            "remote = \"type\"\n",
            "remote = \"type\"\ntyping = \"on\"\n",
            "remote = \"off\"\ntyping = \"on\"\n",
            "typing = \"on\"\n",
            "remote = \"read\"\ntyping = true\n",
            "remote = \"read\"\ntyping = \"yes\"\n",
        ] {
            write(text);
            assert!(!typing(), "{text}");
        }
        remote_pane::turn_typing(dir.path(), true).unwrap();
        // Turned on again or off, reading drops the word: typing is chosen again.
        remote_pane::turn(dir.path(), Some(&from)).unwrap();
        assert!(!typing());
    }

    #[test]
    fn nothing_is_offered_until_both_halves_are_there() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(allowed(dir.path()), None);
        let from = dir.path().join("given");
        std::fs::write(&from, "abc\n").unwrap();
        remote_pane::turn(dir.path(), Some(&from)).unwrap();
        assert_eq!(allowed(dir.path()).as_deref(), Some("abc"));
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(dir.path().join(remote_pane::TOKEN))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600);
        let data = tempfile::tempdir().unwrap();
        std::fs::write(data.path().join(LINK), CONNECTED).unwrap();
        assert!(remote_pane::missing(dir.path(), data.path()).is_empty());
        std::fs::write(dir.path().join(remote_pane::SETTING), "remote = \"type\"\n").unwrap();
        assert_eq!(allowed(dir.path()).as_deref(), Some("abc"));
        let said = remote_pane::missing(dir.path(), data.path());
        assert!(said[0].contains("panes typing on"), "{said:?}");
        assert!(!remote_pane::typing(dir.path()), "\"type\" never types");
        remote_pane::turn(dir.path(), None).unwrap();
        assert_eq!(allowed(dir.path()), None);
    }
}
