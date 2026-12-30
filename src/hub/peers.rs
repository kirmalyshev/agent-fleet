//! The link between two hubs (#2570; `crate::peers` has its files and frames). One hub dials and
//! keeps one WebSocket; tells and receipts cross it both ways, each frame answered. A peer token
//! opens this route and nothing else, and over it there are only the two frames: the far hub
//! sends words, never an event, and this hub writes its own.

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::Json;
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade, rejection};
use axum::extract::{Extension, State as AxState};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use chrono::{DateTime, Utc};
use futures_util::{Sink, SinkExt, Stream, StreamExt};
use serde::Deserialize;
use serde_json::json;
use tokio::sync::{Notify, mpsc, oneshot};

use super::commit::{NOT_WRITTEN, Since};
use super::phones::invisible;
use super::{Accepted, Hub, Reject, Scope, Shared, Tokens, canonical, error, reject, same};
use crate::agent_id::{peer_of, short};
use crate::event::{
    Actor, ActorKind, AgentState, COORDINATOR, Envelope, Known, MsgDelivered, MsgRead, MsgSent,
    TellKind,
};
use crate::peers::{self, Carried, Dialed, Frame, LinkState, Receipt};
use crate::state::{STILL_WAITING, TellPhase};

/// How often the hub looks for reminders, receipts and links to dial.
const TICK: Duration = Duration::from_secs(1);
const PING: Duration = Duration::from_secs(15);
/// A link that said nothing this long is down.
const SILENT: Duration = Duration::from_secs(45);
/// How long one frame waits for its reply.
const REPLY: Duration = Duration::from_secs(10);
const REDIAL: Duration = Duration::from_secs(5);
/// The longest a failing dial waits before the next.
const REDIAL_MOST: Duration = Duration::from_secs(60);
/// A link that lived this long ended on its own account: the next dial does not wait longer.
/// Over `REDIAL_MOST`, so that two hubs taking one place from each other never reach it.
const LIVED: Duration = Duration::from_secs(120);
/// How long without a second connection or a short link before its lines are said again.
const QUIET: Duration = Duration::from_secs(600);
/// The longest a refused receipt waits before it goes again.
const REFUSED_AGAIN: Duration = Duration::from_secs(3600);
/// Unread tells of one peer this hub holds before it takes no more.
const MAX_WAITING: usize = 200;
/// The project of the events this hub writes for a peer.
const PROJECT: &str = "peer";

type Pending = Arc<Mutex<BTreeMap<u64, oneshot::Sender<Option<String>>>>>;

/// A link that is up.
#[derive(Clone)]
pub(super) struct Link {
    out: mpsc::UnboundedSender<String>,
    pending: Pending,
    next: Arc<std::sync::atomic::AtomicU64>,
    /// Told to end it.
    gone: Arc<Notify>,
    stands: Arc<Stands>,
}

/// What a link stands on: the line of a file that must still be there.
enum Stands {
    /// This hub dialed it: its line in `peers`.
    Dialed(Dialed),
    /// It dialed in: the token it showed, in `peer-tokens`.
    Token(String),
}

enum Failed {
    /// The far hub said no.
    Refused(String),
    /// No reply: the frame may or may not have arrived.
    Lost,
}

impl Link {
    async fn call(&self, frame: impl FnOnce(u64) -> Frame) -> Result<(), Failed> {
        let req = self.next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let (tx, rx) = oneshot::channel();
        self.pending.lock().unwrap().insert(req, tx);
        let sent = serde_json::to_string(&frame(req))
            .ok()
            .is_some_and(|text| self.out.send(text).is_ok());
        let reply = match sent {
            true => tokio::time::timeout(REPLY, rx).await.ok(),
            false => None,
        };
        self.pending.lock().unwrap().remove(&req);
        match reply {
            Some(Ok(None)) => Ok(()),
            Some(Ok(Some(why))) => Err(Failed::Refused(why)),
            Some(Err(_)) | None => Err(Failed::Lost),
        }
    }
}

/// The hub's side of its links.
#[derive(Default)]
pub(super) struct Peers {
    links: BTreeMap<String, Link>,
    /// Counts the links that came up or went down, so that a kept board is built again.
    pub(super) turns: u64,
    /// Where the files of the links are, once `start` ran.
    dir: Option<PathBuf>,
    /// When each link last came up or went down.
    changed: BTreeMap<String, DateTime<Utc>>,
    /// The names that stand in either file, as last read.
    listed: BTreeSet<String>,
    /// The peers whose link another connection took, or ended soon after it was up, and when
    /// last: while so, its comings and goings are not said.
    unsteady: BTreeMap<String, Instant>,
    /// What was last said of each file of the links that could not be read, or of names that
    /// stand in both.
    said: BTreeMap<&'static str, String>,
    /// The receipt each tell's far hub has taken. Not kept: after a restart they go again, and
    /// the far hub's table ignores a repeat.
    receipted: BTreeMap<String, Receipt>,
    /// The receipts the far hub refused: which, how often, and not to go again before when.
    refused: BTreeMap<String, (Receipt, u32, Instant)>,
    /// What the last dial of each peer failed with and how long it then waited, until a link
    /// to it has lived.
    failing: BTreeMap<String, (String, Duration)>,
}

impl Peers {
    /// The far hub said no to a receipt. It may yet take it (it logs a tell only after this hub
    /// took it), so it goes again, each time later. True the first time.
    fn refuse(&mut self, id: &str, what: Receipt, now: Instant) -> bool {
        let tries = match self.refused.get(id) {
            Some((was, tries, _)) if *was == what => tries + 1,
            _ => 0,
        };
        let wait = Duration::from_secs(1 << tries.min(20)).min(REFUSED_AGAIN);
        self.refused
            .insert(id.to_string(), (what, tries, now + wait));
        tries == 0
    }

    /// Whether this receipt still waits out a refusal.
    fn held_back(&self, id: &str, what: Receipt, now: Instant) -> bool {
        self.refused
            .get(id)
            .is_some_and(|(was, _, until)| *was == what && now < *until)
    }

    /// A dial that failed: whether it says something the last one did not, and how long to wait
    /// before the next.
    fn dial_failed(&mut self, peer: &str, why: &str) -> (bool, Duration) {
        let was = self.failing.get(peer);
        let new = was.is_none_or(|(said, _)| said != why);
        let wait = was.map_or(REDIAL, |(_, wait)| (*wait * 2).min(REDIAL_MOST));
        self.failing
            .insert(peer.to_string(), (why.to_string(), wait));
        (new, wait)
    }

    /// A dialed link that ended after `lived`: how long to wait before the next dial. One that
    /// ended soon counts as a failed dial, as when another takes its place each time.
    fn dial_ended(&mut self, peer: &str, lived: Duration) -> Duration {
        if lived >= LIVED {
            self.failing.remove(peer);
            self.unsteady.remove(peer);
            return REDIAL;
        }
        self.unsteady.insert(peer.to_string(), Instant::now());
        self.dial_failed(peer, "the link ended soon").1
    }

    fn unsteady(&self, peer: &str) -> bool {
        self.unsteady
            .get(peer)
            .is_some_and(|at| at.elapsed() < QUIET)
    }

    /// A new link takes the place of any older one, which may be a dead line, and ends it.
    fn seat(&mut self, peer: &str, link: Link) {
        self.changed.insert(peer.to_string(), Utc::now());
        self.turns += 1;
        match self.links.insert(peer.to_string(), link) {
            Some(old) => {
                old.gone.notify_one();
                if !self.unsteady(peer) {
                    // Also what a stolen token looks like.
                    eprintln!(
                        "agent-fleet hub: a new connection of hub {peer} took the place of the old one; after a lost line that is normal, if it keeps on, its token is used twice"
                    );
                }
                self.unsteady.insert(peer.to_string(), Instant::now());
            }
            None if !self.unsteady(peer) => {
                eprintln!("agent-fleet hub: the link to hub {peer} is up");
            }
            None => {}
        }
    }

    fn unseat(&mut self, peer: &str) -> Option<Link> {
        let link = self.links.remove(peer)?;
        self.changed.insert(peer.to_string(), Utc::now());
        self.turns += 1;
        Some(link)
    }

    /// `what`, when it was not the last thing said under `key`; "" forgets it.
    fn say_once(&mut self, key: &'static str, what: String) {
        let last = self.said.entry(key).or_default();
        if *last != what {
            if !what.is_empty() {
                eprintln!("agent-fleet hub: {what}");
            }
            *last = what;
        }
    }

    /// `read`, or `None` with why said once.
    fn readable<T>(&mut self, key: &'static str, read: anyhow::Result<T>) -> Option<T> {
        let why = read
            .as_ref()
            .err()
            .map(|e| format!("{e:#}"))
            .unwrap_or_default();
        self.say_once(key, why);
        read.ok()
    }

    /// Ends every link whose line is gone from its file: `peer rm`, or a new `mint-token`. A file
    /// that cannot be read says nothing of its links: they stay.
    fn prune(&mut self) {
        let Some(dir) = self.dir.clone() else { return };
        let dialed = self.readable(peers::DIALED, peers::dialed(&dir.join(peers::DIALED)));
        let tokens = self.readable(peers::TOKENS, peers::tokens(&dir.join(peers::TOKENS)));
        if let (Some(dialed), Some(tokens)) = (&dialed, &tokens) {
            let both: Vec<&str> = dialed
                .iter()
                .filter(|d| tokens.iter().any(|(n, _)| *n == d.name))
                .map(|d| d.name.as_str())
                .collect();
            let what = match both.is_empty() {
                true => String::new(),
                false => format!(
                    "hub {} both dials in and is dialed: each way takes the other's place; `agent-fleet peer rm` it and set up one",
                    both.join(", ")
                ),
            };
            self.say_once("both", what);
            // A hub taken out of both files is listed no more, unless a tell is with it.
            let listed: BTreeSet<String> = dialed
                .iter()
                .map(|d| d.name.clone())
                .chain(tokens.iter().map(|(n, _)| n.clone()))
                .collect();
            if listed != self.listed {
                self.listed = listed;
                self.turns += 1;
            }
        }
        let gone: Vec<String> = self
            .links
            .iter()
            .filter(|(name, link)| match &*link.stands {
                Stands::Dialed(entry) => dialed.as_ref().is_some_and(|d| !d.contains(entry)),
                Stands::Token(token) => tokens.as_ref().is_some_and(|tokens| {
                    !tokens
                        .iter()
                        .any(|(n, t)| n == *name && same(t.as_bytes(), token.as_bytes()))
                }),
            })
            .map(|(name, _)| name.clone())
            .collect();
        for name in gone {
            if let Some(link) = self.unseat(&name) {
                link.gone.notify_one();
                eprintln!("agent-fleet hub: the link to hub {name} is closed, it was removed");
            }
        }
    }

    /// The link to `peer`, if it is up and may still stand.
    fn link(&mut self, peer: &str) -> Option<Link> {
        self.prune();
        self.links.get(peer).cloned()
    }

    /// Each side this hub has a link's line for, and whether that link is up.
    fn states(&self) -> anyhow::Result<Vec<LinkState>> {
        let Some(dir) = &self.dir else {
            return Ok(Vec::new());
        };
        let dialed = peers::dialed(&dir.join(peers::DIALED))?;
        let tokens = peers::tokens(&dir.join(peers::TOKENS))?;
        let sides = dialed
            .into_iter()
            .map(|d| (d.name, true))
            .chain(tokens.into_iter().map(|(name, _)| (name, false)));
        Ok(sides
            .map(|(name, dials)| {
                let up = self
                    .links
                    .get(&name)
                    .is_some_and(|l| matches!(&*l.stands, Stands::Dialed(_)) == dials);
                let since = self.changed.get(&name).copied();
                LinkState {
                    name,
                    dials,
                    up,
                    since,
                }
            })
            .collect())
    }
}

#[derive(serde::Serialize)]
pub(super) struct PeerLink {
    name: String,
    connected: bool,
    /// Since when it is down; absent for one that was not up since the hub started.
    #[serde(skip_serializing_if = "Option::is_none")]
    since: Option<DateTime<Utc>>,
}

/// Takes a link's place in the hub and gives it up however the link ends.
struct Seat {
    hub: Shared,
    peer: String,
    link: Link,
}

impl Drop for Seat {
    fn drop(&mut self) {
        let mut hub = self.hub.lock().unwrap_or_else(|e| e.into_inner());
        // A newer link of the same peer stays.
        if hub
            .peers
            .links
            .get(&self.peer)
            .is_some_and(|l| l.out.same_channel(&self.link.out))
        {
            hub.peers.unseat(&self.peer);
            if !hub.peers.unsteady(&self.peer) {
                eprintln!("agent-fleet hub: the link to hub {} is down", self.peer);
            }
        }
        self.link.pending.lock().unwrap().clear();
    }
}

/// One link, from the socket up to its end.
async fn carry<S, M, E>(
    hub: Shared,
    peer: String,
    mut socket: S,
    text: fn(String) -> M,
    ping: fn() -> M,
    read: fn(M) -> Option<String>,
    stands: Stands,
) where
    S: Stream<Item = Result<M, E>> + Sink<M> + Unpin,
{
    let (out, mut outbox) = mpsc::unbounded_channel();
    let link = Link {
        out,
        pending: Pending::default(),
        next: Arc::default(),
        gone: Arc::default(),
        stands: Arc::new(stands),
    };
    let gone = link.gone.clone();
    hub.lock().unwrap().peers.seat(&peer, link.clone());
    let seat = Seat { hub, peer, link };
    let mut tick = tokio::time::interval(PING);
    let mut heard = tokio::time::Instant::now();
    loop {
        let send = tokio::select! {
            said = socket.next() => {
                let Some(Ok(said)) = said else { break };
                heard = tokio::time::Instant::now();
                if let Some(said) = read(said) {
                    seat.hear(&said);
                }
                continue;
            }
            Some(frame) = outbox.recv() => text(frame),
            _ = gone.notified() => break,
            _ = tick.tick() => {
                if heard.elapsed() > SILENT {
                    break;
                }
                ping()
            }
        };
        if !matches!(
            tokio::time::timeout(REPLY, socket.send(send)).await,
            Ok(Ok(()))
        ) {
            break;
        }
    }
}

impl Seat {
    /// Whether what this link says is still taken: it holds the peer's place and may stand.
    fn seated(&self, hub: &mut Hub) -> bool {
        hub.peers
            .link(&self.peer)
            .is_some_and(|l| l.out.same_channel(&self.link.out))
    }

    /// One frame from the far hub. A frame of a later version this one cannot read is passed by:
    /// its sender hears no reply and says so.
    fn hear(&self, said: &str) {
        let Ok(frame) = serde_json::from_str::<Frame>(said) else {
            return;
        };
        let since = Since::now(&self.hub);
        let (req, done) = match frame {
            Frame::Reply { req, refused } => {
                if let Some(waits) = self.link.pending.lock().unwrap().remove(&req) {
                    let _ = waits.send(refused.as_deref().map(one_line));
                }
                return;
            }
            Frame::Tell { req, tell } => {
                let mut hub = self.hub.lock().unwrap();
                if !self.seated(&mut hub) {
                    return;
                }
                (req, hub.peer_take(&self.peer, tell))
            }
            Frame::Receipt { req, id, what } => {
                let mut hub = self.hub.lock().unwrap();
                if !self.seated(&mut hub) {
                    return;
                }
                (req, hub.peer_heard(&self.peer, &id, what))
            }
        };
        // The far hub logs on this reply, so it waits for the commit as a request's answer does
        // (`commit::committed`), off the link's own loop.
        let (hub, out) = (self.hub.clone(), self.link.out.clone());
        tokio::spawn(async move {
            let done = if since.committed(&hub).await {
                done
            } else {
                Err(NOT_WRITTEN.into())
            };
            let reply = Frame::Reply {
                req,
                refused: done.err(),
            };
            if let Ok(reply) = serde_json::to_string(&reply) {
                let _ = out.send(reply);
            }
        });
    }
}

fn why(r: Reject) -> String {
    match r {
        Reject::BadRequest(m) | Reject::Forbidden(m) | Reject::Conflict(m) => m,
        Reject::Internal(m) => format!("the hub failed: {m}"),
    }
}

/// Words from another hub as they may be typed into a pane: one line, so that none of them
/// reads as a fleet line of its own, and nothing a reader does not see or that reorders them.
fn one_line(text: &str) -> String {
    text.chars()
        .filter_map(|c| match invisible(c) {
            false => Some(c),
            true => c.is_whitespace().then_some(' '),
        })
        .collect()
}

/// A short name as it crosses: one word, no path.
fn is_name(name: &str) -> bool {
    let bad = |c: char| c == '/' || c.is_whitespace() || invisible(c);
    !name.is_empty() && name.len() <= 100 && !name.contains(bad)
}

impl Hub {
    fn peer_event(&mut self, id: &str, body: Known, re: Option<&str>) -> Result<(), String> {
        let actor = Actor {
            kind: ActorKind::Hub,
            id: id.into(),
        };
        let mut e = Envelope::new(actor, PROJECT, body);
        if let Some(re) = re {
            e = e.re(re);
        }
        self.append(e.into_event()).map(drop).map_err(why)
    }

    /// A tell the hub `peer` sends to an agent here: checked, and written as this hub's own
    /// `msg.sent`.
    fn peer_take(&mut self, peer: &str, tell: Carried) -> Result<(), String> {
        if !canonical(&tell.id) {
            return Err("the tell's id is not a ULID".into());
        }
        // Sent again after a lost reply.
        if self.store.contains(&tell.id).map_err(|e| e.to_string())? {
            return Ok(());
        }
        if !peers::crosses(&tell.kind) {
            return Err(format!(
                "a {} does not cross hubs; {} do",
                tell.kind,
                peers::CROSSING
            ));
        }
        if !is_name(&tell.from) || !is_name(&tell.to) {
            return Err("a name is one word".into());
        }
        let text = one_line(&tell.text);
        if text.trim().is_empty() {
            return Err("the text is empty".into());
        }
        if tell.text.len() > peers::MAX_TEXT
            || tell.reference.len() > 200
            || tell.reference.contains(['\n', '\r'])
        {
            return Err("the text or the ref is too long".into());
        }
        if !crate::files::found(&text).is_empty() {
            return Err("a file does not cross hubs".into());
        }
        let prefix = format!("peer:{peer}/");
        let held = self
            .state
            .queued()
            .filter(|(_, m)| m.msg.from.starts_with(&prefix))
            .count();
        if held >= MAX_WAITING {
            return Err(format!(
                "{MAX_WAITING} tells of yours are still unread here"
            ));
        }
        let to = match tell.to.as_str() {
            COORDINATOR if self.state.coordinator().is_some() => COORDINATOR.to_string(),
            COORDINATOR => return Err("nobody holds the coordinator role there".into()),
            name => match self.state.agents_named(name).as_slice() {
                [one] => (*one).clone(),
                [] => return Err(format!("no agent named {name} is up there")),
                _ => return Err(format!("{name} is more than one agent there")),
            },
        };
        let body = Known::MsgSent(MsgSent {
            to,
            kind: TellKind::parse(&tell.kind).wire().into(),
            reference: one_line(&tell.reference),
            text,
            closes: Vec::new(),
            group: None,
            answer_by: None,
        });
        let actor = Actor {
            kind: ActorKind::Hub,
            id: format!("{prefix}{}", tell.from),
        };
        let mut e = Envelope::new(actor, PROJECT, body);
        e.id = tell.id;
        if let Some(re) = tell.answers.filter(|a| canonical(a)) {
            e = e.re(&re);
        }
        self.append(e.into_event()).map(drop).map_err(why)
    }

    /// The far hub's receipt for a tell sent to it.
    fn peer_heard(&mut self, peer: &str, id: &str, what: Receipt) -> Result<(), String> {
        let Some(p) = self
            .state
            .peer_tells
            .get(id)
            .filter(|p| p.outgoing() && p.peer() == peer)
        else {
            return Err("no such tell was sent to you".into());
        };
        let at = Utc::now();
        let phase = match what {
            Receipt::Delivered => TellPhase::Delivered { at },
            Receipt::Read => TellPhase::Read { at },
            Receipt::Failed => TellPhase::Failed { at },
        };
        if p.phase.next(phase).is_none() {
            return Ok(());
        }
        let body = match what {
            Receipt::Read => Known::MsgRead(MsgRead {}),
            Receipt::Delivered | Receipt::Failed => Known::MsgDelivered(MsgDelivered {
                to: p.to.clone(),
                observed: AgentState::Unknown,
                rung: None,
                attempts: Some(u32::from(what == Receipt::Delivered)),
                ack: true,
                session: None,
                taken: false,
            }),
        };
        self.peer_event(&format!("peer:{peer}"), body, Some(id))
    }

    /// The hubs linked since this one started and those the tells across hubs are with, and
    /// whether each is connected now, as the board shows them. From the record `peer ls` reads.
    pub(super) fn peer_links(&self) -> Vec<PeerLink> {
        let listed = |name: &&String| {
            self.peers.listed.contains(*name) || self.peers.links.contains_key(*name)
        };
        let names: BTreeSet<&str> = self
            .state
            .peer_tells
            .values()
            .map(|p| p.peer())
            .chain(self.peers.changed.keys().filter(listed).map(String::as_str))
            .collect();
        names
            .into_iter()
            .map(|name| {
                let connected = self.peers.links.contains_key(name);
                PeerLink {
                    name: name.into(),
                    connected,
                    since: (!connected)
                        .then(|| self.peers.changed.get(name).copied())
                        .flatten(),
                }
            })
            .collect()
    }

    /// The receipts owed over the links that are up.
    fn peer_owed(&mut self) -> Vec<(Link, String, Receipt)> {
        let tells = &self.state.peer_tells;
        self.peers.receipted.retain(|id, _| tells.contains_key(id));
        self.peers.refused.retain(|id, _| tells.contains_key(id));
        let now = Instant::now();
        tells
            .iter()
            .filter(|(_, p)| !p.outgoing())
            .filter_map(|(id, p)| {
                let what = match p.phase {
                    TellPhase::Delivered { .. } => Receipt::Delivered,
                    TellPhase::Read { .. } => Receipt::Read,
                    TellPhase::Failed { .. } => Receipt::Failed,
                    TellPhase::Sent | TellPhase::Answered { .. } => return None,
                };
                let link = self.peers.links.get(p.peer())?;
                (self.peers.receipted.get(id) != Some(&what)
                    && !self.peers.held_back(id, what, now))
                .then(|| (link.clone(), id.clone(), what))
            })
            .collect()
    }

    /// Tells each sender, once, of a question to another hub that nobody answered in time.
    fn peer_remind(&mut self, dialed: &[Dialed], now: DateTime<Utc>) {
        let due: Vec<_> = self
            .state
            .peer_tells
            .iter()
            .filter(|(_, p)| p.outgoing() && p.unanswered() && !p.chase.told())
            .filter(|(_, p)| {
                let hours = dialed
                    .iter()
                    .find(|d| d.name == p.peer())
                    .map_or(peers::REMIND_HOURS, |d| d.remind_hours);
                now - p.since >= chrono::Duration::hours(hours.into())
            })
            .map(|(id, p)| {
                let text = format!(
                    "no answer from {} after {}h to your {} (it is {})",
                    p.to,
                    (now - p.since).num_hours(),
                    p.kind,
                    p.phase.word()
                );
                let tell = MsgSent {
                    to: self.state.current(&p.from).to_string(),
                    kind: STILL_WAITING.into(),
                    reference: p.reference.clone(),
                    text,
                    closes: Vec::new(),
                    group: None,
                    answer_by: None,
                };
                (id.clone(), tell)
            })
            .collect();
        for (id, tell) in due {
            if let Err(e) = self.peer_event("hub", Known::MsgSent(tell), Some(&id)) {
                eprintln!("agent-fleet hub: cannot tell the sender of {id}: {e}");
            }
        }
    }
}

#[derive(Deserialize)]
pub(super) struct TellBody {
    actor: Actor,
    project: String,
    /// `peer:<peer>/<name>`.
    to: String,
    kind: String,
    #[serde(rename = "ref")]
    reference: String,
    text: String,
    #[serde(default)]
    answers: Option<String>,
}

/// `POST /peer/tell`, for this hub's own agents: sent only when the far hub has taken it, and
/// logged here only then. Nothing is queued.
pub(super) async fn post_tell(
    AxState(hub): AxState<Shared>,
    Extension(scope): Extension<Scope>,
    Json(b): Json<TellBody>,
) -> Response {
    match send(&hub, &scope, b).await {
        Ok(a) => Json(json!({ "id": a.id })).into_response(),
        Err(r) => reject(r),
    }
}

async fn send(hub: &Shared, scope: &Scope, b: TellBody) -> Result<Accepted, Reject> {
    if b.actor.kind != ActorKind::Agent || !scope.may_post(&b.actor) {
        return Err(Reject::Forbidden(format!(
            "this token may not tell as {}",
            b.actor.id
        )));
    }
    let Some((peer, name)) = peer_of(&b.to).zip(b.to.split_once('/').map(|x| x.1)) else {
        return Err(Reject::BadRequest(format!(
            "{:?} is not peer:<hub>/<agent>",
            b.to
        )));
    };
    if !peers::crosses(&b.kind) {
        return Err(Reject::BadRequest(format!(
            "a {} does not cross hubs; {} do",
            b.kind,
            peers::CROSSING
        )));
    }
    if b.text.len() > peers::MAX_TEXT {
        return Err(Reject::BadRequest(format!(
            "the text is over {} bytes",
            peers::MAX_TEXT
        )));
    }
    if !crate::files::found(&b.text).is_empty() {
        return Err(Reject::BadRequest(
            "a file does not cross hubs: say where it can be read".into(),
        ));
    }
    let id = ulid::Ulid::new().to_string();
    let carried = Carried {
        id: id.clone(),
        from: short(&b.actor.id).into(),
        to: name.into(),
        kind: b.kind.clone(),
        reference: b.reference.clone(),
        text: b.text.clone(),
        answers: b.answers.clone(),
    };
    // Once more after a lost reply, under the same id: the far hub takes it once.
    for again in [false, true] {
        let link = hub.lock().unwrap().peers.link(peer);
        let Some(link) = link else {
            let why = match again {
                false => format!(
                    "no link to hub {peer}: it is not set up, or the connection is down; nothing was sent"
                ),
                true => format!("the link to hub {peer} dropped: the tell may have arrived there"),
            };
            return Err(Reject::Conflict(why));
        };
        let tell = carried.clone();
        match link.call(|req| Frame::Tell { req, tell }).await {
            Ok(()) => break,
            Err(Failed::Refused(why)) => {
                return Err(Reject::Conflict(format!("hub {peer} refused it: {why}")));
            }
            Err(Failed::Lost) if !again => {}
            Err(Failed::Lost) => {
                return Err(Reject::Conflict(format!(
                    "hub {peer} did not reply: the tell may have arrived there"
                )));
            }
        }
    }
    let body = Known::MsgSent(MsgSent {
        to: b.to,
        kind: b.kind,
        reference: b.reference,
        text: b.text,
        closes: Vec::new(),
        group: None,
        answer_by: None,
    });
    let mut e = Envelope::new(b.actor, &b.project, body);
    e.id = id;
    if let Some(re) = b.answers.filter(|a| canonical(a)) {
        e = e.re(&re);
    }
    let mut hub = hub.lock().unwrap();
    hub.state.canonical(&mut e);
    hub.append(e.into_event())
}

fn bearer(headers: &HeaderMap) -> Option<&str> {
    headers
        .get(header::AUTHORIZATION)?
        .to_str()
        .ok()?
        .strip_prefix("Bearer ")
}

/// `GET /peer/link`: the other hub dials in. Only a peer token opens it, read at each dial.
pub(super) async fn accept(
    AxState(hub): AxState<Shared>,
    Extension(tokens): Extension<Arc<Tokens>>,
    headers: HeaderMap,
    ws: Result<WebSocketUpgrade, rejection::WebSocketUpgradeRejection>,
) -> Response {
    let known = tokens.peers_dir.as_deref().and_then(|dir| {
        let file = dir.join(peers::TOKENS);
        let token = bearer(&headers)?.to_string();
        let peer = peers::accepted(&file, &token, same)?;
        Some((token, peer))
    });
    let Some((token, peer)) = known else {
        return error(StatusCode::UNAUTHORIZED, "missing or wrong peer token");
    };
    match ws {
        Ok(ws) => ws
            .max_message_size(peers::MAX_FRAME)
            .on_upgrade(move |socket: WebSocket| {
                carry(
                    hub,
                    peer,
                    socket,
                    |t| Message::Text(t.into()),
                    || Message::Ping(Default::default()),
                    |m| match m {
                        Message::Text(t) => Some(t.as_str().to_string()),
                        _ => None,
                    },
                    Stands::Token(token),
                )
            }),
        Err(e) => e.into_response(),
    }
}

/// `GET /peers`, for the operator: each link's side and state.
pub(super) async fn get_links(
    AxState(hub): AxState<Shared>,
    Extension(scope): Extension<Scope>,
) -> Response {
    if !matches!(scope, Scope::Shared(_)) {
        return error(
            StatusCode::FORBIDDEN,
            "only the shared token reads the links",
        );
    }
    match hub.lock().unwrap().peers.states() {
        Ok(links) => Json(links).into_response(),
        Err(e) => error(StatusCode::INTERNAL_SERVER_ERROR, &format!("{e:#}")),
    }
}

/// Dials `to` and carries the link until it ends: how long it was up.
async fn dial(hub: &Shared, to: &Dialed) -> anyhow::Result<Duration> {
    use tokio_tungstenite::tungstenite::client::IntoClientRequest;
    use tokio_tungstenite::tungstenite::protocol::WebSocketConfig;
    use tokio_tungstenite::tungstenite::{Message, http};
    let url = format!(
        "{}/peer/link",
        to.url.trim_end_matches('/').replacen("http", "ws", 1)
    );
    let mut request = url.into_client_request()?;
    let bearer = http::HeaderValue::from_str(&format!("Bearer {}", to.token))?;
    request
        .headers_mut()
        .insert(http::header::AUTHORIZATION, bearer);
    let config = WebSocketConfig::default().max_message_size(Some(peers::MAX_FRAME));
    let dialing = tokio_tungstenite::connect_async_with_config(request, Some(config), true);
    let (socket, _) = tokio::time::timeout(REPLY, dialing).await??;
    let up = Instant::now();
    carry(
        hub.clone(),
        to.name.clone(),
        socket,
        |t| Message::Text(t.into()),
        || Message::Ping(Default::default()),
        |m| match m {
            Message::Text(t) => Some(t.as_str().to_string()),
            _ => None,
        },
        Stands::Dialed(to.clone()),
    )
    .await;
    Ok(up.elapsed())
}

/// The hub's work for its peers: dials those its `peers` file names, sends the receipts it owes
/// and the reminders that are due. The file is read each time, so `peer add` and `peer rm` take
/// effect without a restart.
pub(super) fn start(hub: &Shared, dir: PathBuf) {
    hub.lock().unwrap().peers.dir = Some(dir.clone());
    tokio::spawn(run(Arc::downgrade(hub), dir));
}

async fn run(hub: std::sync::Weak<Mutex<Hub>>, dir: PathBuf) {
    // The dropped set aborts the dials with the hub.
    let mut dials = tokio::task::JoinSet::new();
    let mut up: BTreeMap<String, (Dialed, tokio::task::AbortHandle)> = BTreeMap::new();
    while let Some(hub) = hub.upgrade() {
        // A `peers` file that cannot be read leaves the dials as they are.
        let read = peers::dialed(&dir.join(peers::DIALED)).ok();
        let dialed = read.clone().unwrap_or_default();
        while dials.try_join_next().is_some() {}
        up.retain(|name, (entry, task)| {
            let wanted = read.is_none() || dialed.iter().any(|d| d.name == *name && d == entry);
            if !wanted {
                task.abort();
            }
            wanted && !task.is_finished()
        });
        for to in &dialed {
            if !up.contains_key(&to.name) {
                let (hub, entry) = (hub.clone(), to.clone());
                let task = dials.spawn(async move {
                    let wait = match dial(&hub, &entry).await {
                        Ok(lived) => hub.lock().unwrap().peers.dial_ended(&entry.name, lived),
                        Err(e) => {
                            let why = format!("{e:#}");
                            let mut hub = hub.lock().unwrap();
                            let (new, next) = hub.peers.dial_failed(&entry.name, &why);
                            if new {
                                eprintln!("agent-fleet hub: cannot dial hub {}: {why}", entry.name);
                            }
                            next
                        }
                    };
                    tokio::time::sleep(wait).await;
                });
                up.insert(to.name.clone(), (to.clone(), task));
            }
        }
        let owed = {
            let mut hub = hub.lock().unwrap();
            hub.peers.prune();
            hub.peer_remind(&dialed, Utc::now());
            hub.peer_owed()
        };
        for (link, id, what) in owed {
            let receipt = id.clone();
            let taken = link
                .call(|req| Frame::Receipt {
                    req,
                    id: receipt,
                    what,
                })
                .await;
            match taken {
                Ok(()) => {
                    hub.lock().unwrap().peers.receipted.insert(id, what);
                }
                Err(Failed::Refused(why)) => {
                    let mut hub = hub.lock().unwrap();
                    if hub.peers.refuse(&id, what, Instant::now()) {
                        eprintln!("agent-fleet hub: a receipt for {id} was refused: {why:?}");
                    }
                }
                // No reply: it goes again.
                Err(Failed::Lost) => {}
            }
        }
        drop(hub);
        tokio::time::sleep(TICK).await;
    }
}

#[cfg(test)]
mod tests;
