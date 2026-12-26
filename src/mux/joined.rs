//! Two places behind one port (#2227): the agents' multiplexer as it is, and the coordinator's
//! seat (`crate::seat`), a T3 Code chat, which is one more pane. The chats taken in from T3 Code
//! (`taken.rs`, #2193) are more. Every host has this port, and it reads both files at each
//! listing; without them each call, list and error is the multiplexer's own.
//!
//! **A side that does not answer removes nothing.** While the file says `seated` the chat's pane
//! is listed: with T3 Code closed its state is `unknown`, never gone. It goes when T3 Code says
//! the chat is archived, or the file leaves `seated`. Its pane id stays the same from one chat
//! to the next; the chat's id is its session.
//!
//! This build only reads the chat: every method that would change its pane is refused.

use std::path::PathBuf;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use anyhow::{Result, bail};
use serde_json::{Value, json};
use tokio::sync::watch;

use super::t3code::Unanswered;
use super::taken::{self, Taken};
use super::{Mux, NotTaken, Pane, Panes, Question, Shot, T3Code, T3Settings};
use crate::seat::{At, Place, Read};

/// The chat's pane. No `:`, which would read as a herdr pane of a workspace.
pub(crate) const SEAT_PANE: &str = "t3seat";
const COORDINATOR: &str = "coordinator";
/// The most one question to the chat's server may hold up the list: a server that hangs, unlike
/// one that is closed, never refuses, and the agents' multiplexer is listed in the same call.
const LIMIT: Duration = Duration::from_millis(if cfg!(test) { 300 } else { 2_000 });
/// How long the chat's server may give no answer before the host says T3 Code is not open: a
/// restart or an update of the app is over well inside it.
const AWAY_AFTER: Duration = Duration::from_secs(600);

/// Why the coordinator's chat could not be read: a person helps each in another way.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Away {
    /// No connection to its server, or no answer in time.
    Silent,
    /// The server answered and refused, or there is no token to ask it with.
    Refused,
}

/// The server took no connection or gave nothing back in time.
#[derive(Debug)]
struct NoAnswer;

impl std::fmt::Display for NoAnswer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "no answer within {LIMIT:?}")
    }
}

impl std::error::Error for NoAnswer {}

#[derive(Debug)]
pub struct Joined {
    pub(super) agents: Mux,
    seat: Arc<SeatSide>,
    taken: Arc<Taken>,
}

#[derive(Debug)]
struct SeatSide {
    /// Not on a T3 Code host: its coordinator is in the port already.
    beside: bool,
    data_dir: PathBuf,
    session: String,
    instance: String,
    /// The reader of the chat's server, made again when the file names another.
    server: Mutex<Option<(Place, Arc<T3Code>)>>,
    /// The last answer of a readable file: an unreadable one changes nothing.
    last: Mutex<Option<(Place, String)>>,
    /// Since when the chat could not be read, and why at the last try.
    unread: Mutex<Option<(Instant, Away)>>,
    /// `AWAY_AFTER`; a test sets its own, so that no load decides which side of it a report falls.
    away_after: Mutex<Duration>,
    feed: OnceLock<watch::Sender<Shot>>,
    /// What is wrong now with the file, the server, or a second coordinator: each is read every
    /// two seconds and said when it begins or changes, not each time.
    file_wrong: Said,
    server_wrong: Said,
    twice: Said,
}

#[derive(Debug, Default)]
pub(super) struct Said(Mutex<Option<String>>);

impl Said {
    /// Writes `now` to the host's log unless it is what was last said; whether it did.
    pub(super) fn say(&self, now: Option<String>) -> bool {
        let mut last = self.0.lock().unwrap();
        if *last == now {
            return false;
        }
        let new = now.is_some();
        if let Some(line) = &now {
            eprintln!("agent-fleet host: seat: {line}");
        }
        *last = now;
        new
    }
}

impl Joined {
    pub(super) fn new(agents: Mux, data_dir: PathBuf, session: &str, instance: &str) -> Self {
        let beside = !matches!(agents, Mux::T3Code(_));
        Joined {
            agents,
            taken: Arc::new(Taken::new(data_dir.clone(), session, instance)),
            seat: Arc::new(SeatSide {
                beside,
                data_dir,
                session: session.into(),
                instance: instance.into(),
                server: Mutex::new(None),
                last: Mutex::new(None),
                unread: Mutex::new(None),
                away_after: Mutex::new(AWAY_AFTER),
                feed: OnceLock::new(),
                file_wrong: Said::default(),
                server_wrong: Said::default(),
                twice: Said::default(),
            }),
        }
    }

    /// The agents' multiplexer, and the files of chats that are there.
    pub(super) fn describe(&self) -> String {
        let mut said = self.agents.describe();
        let data = &self.seat.data_dir;
        if self.seat.beside && crate::seat::read(data) != Read::Missing {
            said.push_str(" and a coordinator's seat");
        }
        if taken::read(data) != taken::Read::Missing {
            said.push_str(" and taken chats");
        }
        said
    }

    /// The methods that name one pane go to the side that has it; the list is both.
    pub(super) async fn call(&self, method: &str, p: Value) -> Result<Value> {
        let target = p["target"].as_str().or_else(|| p["pane_id"].as_str());
        if target == Some(SEAT_PANE) {
            return self.seat.call(method).await;
        }
        if let Some(pane) = target.filter(|t| t.starts_with(taken::PANE)) {
            return self.taken_call(method, pane).await;
        }
        let mut answer = Box::pin(super::herdr_call(&self.agents, method, p)).await?;
        if method == "agent.list"
            && let Some(agents) = answer["agents"].as_array_mut()
        {
            if let Some(chat) = self.seat.panes().await.get(SEAT_PANE) {
                // Two agents of one id would take turns in the log: the one with a pane stays.
                let twice = agents.iter().any(|a| a["name"] == COORDINATOR);
                self.seat.twice.say(twice.then(|| {
                    format!(
                        "a `{COORDINATOR}` runs in a pane while the seat file says it sits in \
                         a chat; the chat is left out"
                    )
                }));
                if !twice {
                    agents.push(self.seat.info(chat));
                }
            }
            let mut left_out = Vec::new();
            for (pane, chat) in self.taken.panes().await {
                let name = chat.name.clone().unwrap_or_default();
                if name == COORDINATOR || agents.iter().any(|a| a["name"] == name.as_str()) {
                    left_out.push(name);
                } else {
                    agents.push(info(&pane, &chat, self.taken.thread(&pane)));
                }
            }
            self.taken.left_out(&left_out);
        }
        Ok(answer)
    }

    /// Of a taken chat there is its state and nothing else: its text is never read.
    async fn taken_call(&self, method: &str, pane: &str) -> Result<Value> {
        match method {
            "agent.get" => match self.taken.panes().await.get(pane) {
                Some(p) => Ok(json!({ "agent": info(pane, p, self.taken.thread(pane)) })),
                None => Err(NotTaken(format!("pane_not_found: {pane}")).into()),
            },
            "pane.process_info" => bail!("unknown_method: a T3 Code chat has no process"),
            _ => Err(NotTaken(format!(
                "unknown_method: {method} on a chat taken in from T3 Code, which is only listed"
            ))
            .into()),
        }
    }

    /// The taken chat in `pane`.
    pub(super) fn taken_chat(&self, pane: &str) -> Option<taken::Chat> {
        self.taken.chat(pane)
    }

    pub(super) fn taken_chats(&self) -> Vec<taken::Chat> {
        self.taken.listed()
    }

    pub(super) fn released(&self, pane: &str) -> bool {
        self.taken.released(pane)
    }

    /// `Mux::question`. A chat is never said to be clear unless its own side was asked, and
    /// this build asks neither; every other pane is the agents' side's.
    pub(super) async fn question(&self, pane: &str) -> Question {
        if pane == SEAT_PANE || pane.starts_with(taken::PANE) {
            return Question::Unread;
        }
        Box::pin(self.agents.question(pane)).await
    }

    /// `Mux::lists`: of the chat, its own side's word.
    pub(super) async fn lists(&self, pane: &str) -> Result<bool> {
        if pane == SEAT_PANE {
            return self.seat.lists().await;
        }
        if pane.starts_with(taken::PANE) {
            return self.taken.lists(pane).await;
        }
        Box::pin(self.agents.lists(pane)).await
    }

    pub(super) fn away(&self) -> Option<Away> {
        let unread = *self.seat.unread.lock().unwrap();
        unread
            .filter(|(since, _)| since.elapsed() >= *self.seat.away_after.lock().unwrap())
            .map(|(_, why)| why)
    }

    #[cfg(test)]
    pub(super) fn set_away_after(&self, after: Duration) {
        *self.seat.away_after.lock().unwrap() = after;
    }

    pub(super) async fn subscribe(&self, subs: &Value) -> Result<super::herdr::Sub> {
        let of_chats = subs.as_array().is_some_and(|s| {
            s.iter()
                .filter_map(|s| s["pane_id"].as_str())
                .any(|p| p == SEAT_PANE || p.starts_with(taken::PANE))
        });
        if !of_chats {
            return Box::pin(super::herdr_subscribe(&self.agents, subs.clone())).await;
        }
        let (seat, taken) = (self.seat.clone(), self.taken.clone());
        let chats = move || {
            let (seat, taken) = (seat.clone(), taken.clone());
            async move {
                let mut panes = seat.panes().await;
                panes.extend(taken.panes().await);
                Ok(panes)
            }
        };
        let first = chats().await?;
        Ok(super::herdr::Sub::Polled(super::feed(
            &self.seat.feed,
            first,
            subs,
            chats,
        )))
    }
}

impl SeatSide {
    /// The chat the file seats here, with its server.
    fn chat(&self) -> Option<(Place, String)> {
        if !self.beside {
            return None;
        }
        let now = match crate::seat::read(&self.data_dir) {
            Read::Seat(s) => match s.at {
                At::Seated { place, thread } if place.session == self.session => {
                    Some((place, thread))
                }
                _ => None,
            },
            Read::Missing => None,
            Read::Unreadable(why) => {
                self.file_wrong.say(Some(format!("{why}; kept as it was")));
                return self.last.lock().unwrap().clone();
            }
        };
        self.file_wrong.say(None);
        self.last.lock().unwrap().clone_from(&now);
        now
    }

    fn server(&self, place: &Place) -> Result<Arc<T3Code>> {
        let mut server = self.server.lock().unwrap();
        if let Some((at, t3)) = &*server
            && at == place
        {
            return Ok(t3.clone());
        }
        let t3 = Arc::new(T3Code::new(
            T3Settings {
                url: place.url.clone(),
                token_file: place.token_file.clone(),
                project: String::new(),
                data_dir: self.data_dir.clone(),
            },
            &self.instance,
        )?);
        *server = Some((place.clone(), t3.clone()));
        Ok(t3)
    }

    /// The chat's pane, or none. It never fails: a server that does not answer leaves the pane
    /// with its state unknown.
    async fn panes(&self) -> Panes {
        let Some((place, thread)) = self.chat() else {
            *self.unread.lock().unwrap() = None;
            return Panes::new();
        };
        let status = match self.server(&place) {
            Ok(t3) => within_limit(t3.thread_status(&thread)).await,
            Err(e) => Err(e),
        };
        self.server_wrong
            .say(status.as_ref().err().map(|e| format!("T3 Code: {e:#}")));
        {
            let mut unread = self.unread.lock().unwrap();
            *unread = status.as_ref().err().map(|e| {
                let why = if e.is::<NoAnswer>() || e.is::<Unanswered>() {
                    Away::Silent
                } else {
                    Away::Refused
                };
                (unread.map_or_else(Instant::now, |(since, _)| since), why)
            });
        }
        let status = match status {
            Ok(Some(status)) => status,
            // Archived, or not found: proof that the chat is over.
            Ok(None) => return Panes::new(),
            Err(_) => "unknown",
        };
        let pane = Pane {
            name: Some(COORDINATOR.into()),
            cwd: String::new(),
            kind: Some(place.program.clone()),
            status,
            server: 0,
        };
        Panes::from([(SEAT_PANE.to_string(), pane)])
    }

    /// Whether the chat is there: `false` only when T3 Code itself says it is over, an error
    /// when it does not answer or no chat is seated, which proves no close.
    async fn lists(&self) -> Result<bool> {
        let Some((place, thread)) = self.chat() else {
            bail!("seat: no chat is seated, and nothing says the last one is over");
        };
        let t3 = self.server(&place)?;
        Ok(within_limit(t3.thread_status(&thread)).await?.is_some())
    }

    /// herdr's record of the chat's pane. Its session is the chat's id.
    fn info(&self, pane: &Pane) -> Value {
        let thread = self.last.lock().unwrap().clone().map(|(_, t)| t);
        info(SEAT_PANE, pane, thread)
    }

    async fn call(&self, method: &str) -> Result<Value> {
        match method {
            "agent.get" => match self.panes().await.get(SEAT_PANE) {
                Some(p) => Ok(json!({ "agent": self.info(p) })),
                None => Err(NotTaken(format!("pane_not_found: {SEAT_PANE}")).into()),
            },
            "agent.read" | "pane.read" => {
                let Some((place, thread)) = self.chat() else {
                    return Err(NotTaken(format!("pane_not_found: {SEAT_PANE}")).into());
                };
                let t3 = self.server(&place)?;
                let text = within_limit(t3.transcript(&thread)).await?;
                Ok(json!({ "read": { "text": text } }))
            }
            "pane.process_info" => bail!("unknown_method: a T3 Code chat has no process"),
            _ => Err(NotTaken(format!(
                "unknown_method: {method} on the coordinator's chat, which is only read"
            ))
            .into()),
        }
    }
}

/// herdr's record of a chat's pane.
fn info(id: &str, pane: &Pane, thread: Option<String>) -> Value {
    json!({
        "pane_id": id,
        "name": pane.name,
        "agent": pane.kind,
        "agent_status": pane.status,
        "agent_session": { "value": thread, "agent": pane.kind },
        "cwd": pane.cwd,
    })
}

pub(super) async fn within_limit<T>(asked: impl Future<Output = Result<T>>) -> Result<T> {
    tokio::time::timeout(LIMIT, asked)
        .await
        .unwrap_or_else(|_| Err(NoAnswer.into()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_problem_is_said_when_it_begins_or_changes_and_not_again() {
        let said = Said::default();
        let say = |s: Option<&str>| said.say(s.map(str::to_string));
        assert!(!say(None));
        assert!(say(Some("a")) && !say(Some("a")) && say(Some("b")));
        assert!(!say(None) && say(Some("b")), "back again is new");
    }

    /// A server that takes the request and never answers holds up the list only shortly.
    #[tokio::test]
    async fn a_hung_t3code_does_not_hold_up_the_list() {
        let server = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", server.local_addr().unwrap());
        let held = tokio::spawn(async move {
            let mut taken = Vec::new();
            while let Ok((stream, _)) = server.accept().await {
                taken.push(stream);
            }
        });
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("tok"), "tok\n").unwrap();
        let seat = json!({"version": 1, "attempt": "a", "state": "seated", "session": "s",
            "program": "p", "url": url, "token_file": dir.path().join("tok"),
            "thread": "mcp:chat"});
        std::fs::write(crate::seat::path(dir.path()), seat.to_string()).unwrap();
        let joined = Joined::new(Mux::herdr("/unused"), dir.path().into(), "s", "i");
        let asked = std::time::Instant::now();
        let panes = joined.seat.panes().await;
        assert_eq!(panes[SEAT_PANE].status, "unknown");
        assert!(asked.elapsed() < LIMIT * 4, "{:?}", asked.elapsed());
        held.abort();
    }

    use crate::mux::{NotTaken, herdr_call, herdr_subscribe, serve};
    use std::path::Path;
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

    /// A herdr socket with one agent that keeps each request it got.
    fn herdr(dir: &Path) -> (Mux, Arc<Mutex<Vec<String>>>) {
        let sock = dir.join("herdr.sock");
        let listener = tokio::net::UnixListener::bind(&sock).unwrap();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let log = seen.clone();
        tokio::spawn(async move {
            loop {
                let (stream, _) = listener.accept().await.unwrap();
                let (rd, mut wr) = stream.into_split();
                let Ok(Some(line)) = BufReader::new(rd).lines().next_line().await else {
                    continue;
                };
                log.lock().unwrap().push(line.clone());
                let reply = if line.contains("no.such") {
                    json!({"id": "fleet", "error": {"code": "unknown_method", "message": "no"}})
                } else {
                    json!({"id": "fleet", "result": {"agents": [{"name": "a", "pane_id": "w:1"}]}})
                };
                let _ = wr.write_all(format!("{reply}\n").as_bytes()).await;
            }
        });
        (Mux::herdr(sock), seen)
    }

    fn said<T: std::fmt::Debug>(r: Result<T>) -> String {
        match r {
            Ok(v) => format!("{v:?}"),
            Err(e) => format!("refused={} {e:#}", e.is::<NotTaken>()),
        }
    }

    /// Every host has the joined port: without the two files it is the multiplexer's own.
    #[tokio::test]
    async fn without_the_files_the_port_answers_as_the_multiplexer_itself() {
        let dir = tempfile::tempdir().unwrap();
        let (url, _) = serve(|_, _| Some(json!({ "threads": [] }))).await;
        std::fs::write(dir.path().join("tok"), "tok\n").unwrap();
        let t3 = T3Settings {
            url,
            token_file: dir.path().join("tok"),
            project: "proj".into(),
            data_dir: dir.path().to_path_buf(),
        };
        let (herdr, seen) = herdr(dir.path());
        let muxes = [
            herdr,
            Mux::Orca(crate::mux::tests::stub(dir.path())),
            Mux::T3Code(Arc::new(T3Code::new(t3, "i").unwrap())),
            Mux::tmux_for_test(),
        ];
        let target = json!({"target": "w:9", "pane_id": "w:9", "workspace_id": "9", "text": "x"});
        for plain in muxes {
            let kind = plain.kind();
            let joined = plain.clone().with_seat(dir.path(), "s", "i");
            assert_eq!(joined.kind(), kind);
            assert_eq!(joined.describe(), plain.describe());
            assert_eq!(joined.renames(), plain.renames(), "{kind}");
            assert_eq!(joined.has_shell(), plain.has_shell(), "{kind}");
            assert_eq!(joined.has_processes("w:9"), plain.has_processes("w:9"));
            assert_eq!(joined.told_instance(), plain.told_instance(), "{kind}");
            assert_eq!(joined.coordinator_away(), None);
            // No test runs a command on a real tmux: its port answers this one itself.
            let tmux = kind == "tmux";
            let methods: &[&str] = if tmux {
                &["no.such"]
            } else {
                &[
                    "agent.list",
                    "agent.get",
                    "agent.read",
                    "pane.send_input",
                    "pane.close",
                    "agent.rename",
                    "pane.process_info",
                    "workspace.close",
                    "no.such",
                ]
            };
            for method in methods {
                let own = said(herdr_call(&plain, method, target.clone()).await);
                let through = said(herdr_call(&joined, method, target.clone()).await);
                assert_eq!(through, own, "{kind} {method}");
            }
            if tmux {
                continue;
            }
            assert_eq!(
                said(joined.lists("w:9").await),
                said(plain.lists("w:9").await)
            );
            assert_eq!(said(joined.server().await), said(plain.server().await));
            let subs = json!([{"type": "pane.agent_status_changed", "pane_id": "w:9"}]);
            let own = said(herdr_subscribe(&plain, subs.clone()).await.map(|_| ()));
            let through = said(herdr_subscribe(&joined, subs).await.map(|_| ()));
            assert_eq!(through, own, "{kind} subscribe");
        }
        // herdr got the very same requests, each twice.
        let seen = seen.lock().unwrap();
        assert!(!seen.is_empty() && seen.len() % 2 == 0, "{seen:?}");
        assert!(seen.chunks(2).all(|c| c[0] == c[1]), "{seen:?}");
    }

    /// The two files are read at each listing: a chat comes, stays over a broken file and goes,
    /// with the port the host built at its start.
    #[tokio::test]
    async fn a_file_that_comes_breaks_or_goes_needs_no_restart() {
        let dir = tempfile::tempdir().unwrap();
        let (herdr, _) = herdr(dir.path());
        let port = herdr.with_seat(dir.path(), "s", "i");
        let names = async || {
            let got = herdr_call(&port, "agent.list", json!({})).await.unwrap();
            let rows = got["agents"].as_array().unwrap();
            rows.iter()
                .map(|a| a["name"].as_str().unwrap().to_string())
                .collect::<Vec<_>>()
        };
        // Nobody answers at the chat's address: it is listed, with its state unknown.
        let chat = json!({"version": 1, "attempt": "a", "state": "seated", "session": "s",
            "program": "claude", "url": "http://127.0.0.1:1", "token_file": "/none",
            "thread": "mcp:chat"});
        let taken = json!({"version": 1, "chats": [{"name": "mine", "session": "s",
            "program": "claude", "url": "http://127.0.0.1:1", "token_file": "/none",
            "thread": "mcp:mine"}]});
        for (file, body, name) in [
            (crate::seat::path(dir.path()), chat, "coordinator"),
            (super::super::taken::path(dir.path()), taken, "mine"),
        ] {
            assert_eq!(names().await, ["a"]);
            std::fs::write(&file, body.to_string()).unwrap();
            assert_eq!(names().await, ["a", name]);
            std::fs::write(&file, "{").unwrap();
            assert_eq!(names().await, ["a", name], "broken changes nothing");
            std::fs::remove_file(&file).unwrap();
            assert_eq!(names().await, ["a"]);
        }
    }

    #[tokio::test]
    async fn a_chat_is_never_clear_unasked_and_other_panes_are_the_agents_sides() {
        let dir = tempfile::tempdir().unwrap();
        let port = Mux::herdr("/s").with_seat(dir.path(), "s", "i");
        assert_eq!(port.question(SEAT_PANE).await, Question::Unread);
        assert_eq!(port.question("t3chat-mine").await, Question::Unread);
        assert_eq!(port.question("w:1").await, Question::Clear);
    }

    /// Not run by `cargo test`: what one listing costs with and without the join.
    #[tokio::test]
    #[ignore]
    async fn listing_cost() {
        let dir = tempfile::tempdir().unwrap();
        let (herdr, _) = herdr(dir.path());
        let joined = herdr.clone().with_seat(dir.path(), "s", "i");
        for _ in 0..3 {
            for (what, port) in [("plain", &herdr), ("joined", &joined)] {
                let began = Instant::now();
                for _ in 0..2000 {
                    herdr_call(port, "agent.list", json!({})).await.unwrap();
                }
                println!("{what}: {:?} a listing", began.elapsed() / 2000);
            }
        }
    }
}
