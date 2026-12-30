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
//! The one thing done to the chat is to send it a line, with `t3 thread send` (the fleet's MCP
//! token only reads), and only while it is proved idle: a text sent
//! into an open question answers it. Every other method that would change its pane is refused.

use std::path::PathBuf;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use serde_json::{Value, json};
use tokio::io::AsyncWriteExt;
use tokio::sync::watch;

use super::t3code::Unanswered;
use super::taken::{self, Taken};
use super::{Mux, NotTaken, Pane, Panes, Question, Shot, T3Code, T3Settings};
use crate::seat::{At, COORDINATOR, Place, Read};

/// The chat's pane. No `:`, which would read as a herdr pane of a workspace.
pub(crate) const SEAT_PANE: &str = "t3seat";
/// The most one question to the chat's server may hold up the list: a server that hangs, unlike
/// one that is closed, never refuses, and the agents' multiplexer is listed in the same call.
const LIMIT: Duration = Duration::from_millis(if cfg!(test) { 300 } else { 2_000 });
/// How long the chat's server may give no answer before the host says T3 Code is not open: a
/// restart or an update of the app is over well inside it.
const AWAY_AFTER: Duration = Duration::from_secs(600);

/// The most `t3 thread send` may take, and the chat's messages may take to show its line.
const SEND_LIMIT: Duration = Duration::from_secs(if cfg!(test) { 10 } else { 20 });
const SHOWN_LIMIT: Duration = Duration::from_secs(if cfg!(test) { 2 } else { 15 });

/// No test starts the `t3` of the machine it runs on.
#[cfg(test)]
pub(crate) fn find_t3() -> Option<PathBuf> {
    None
}

/// The `t3` program, found once: a host run as a service has a short `PATH` (#1901).
#[cfg(not(test))]
pub(crate) fn find_t3() -> Option<PathBuf> {
    static FOUND: OnceLock<PathBuf> = OnceLock::new();
    if let Some(found) = FOUND.get() {
        return Some(found.clone());
    }
    let path = std::env::var_os("PATH").unwrap_or_default();
    let found = std::env::split_paths(&path)
        .chain(crate::tmpdir::home().map(|h| h.join(".local/bin")))
        .chain(["/usr/local/bin", "/opt/homebrew/bin", "/usr/bin"].map(PathBuf::from))
        .map(|d| d.join("t3"))
        .find(|p| {
            use std::os::unix::fs::PermissionsExt;
            std::fs::metadata(p).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
        })?;
    Some(FOUND.get_or_init(|| found).clone())
}

/// Whether `messages` hold `line`; spaces and breaks are dropped, a rendering wraps.
pub(crate) fn times_shown(messages: &str, line: &str) -> usize {
    let flat = |s: &str| s.split_whitespace().collect::<String>();
    flat(messages).matches(&flat(line)).count()
}

/// Sends `text` to the chat `thread` with the program `t3` and waits until its messages show it
/// once more than the `before` times they did. Count those first and ask `T3Code::idle_proved`
/// last, at `looked`: a text into an open question answers it. The text goes in on stdin, as
/// every user of the computer can read a command line. An error leaves it unknown whether the
/// line arrived.
pub(super) async fn send_line(
    t3: &std::path::Path,
    server: &T3Code,
    thread: &str,
    text: &str,
    before: usize,
    looked: Instant,
) -> Result<Value> {
    let mut send = tokio::process::Command::new(t3);
    send.args(["thread", "send", thread, "-"])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true);
    let out = tokio::time::timeout(SEND_LIMIT, async {
        let mut child = send.spawn()?;
        if let Some(mut stdin) = child.stdin.take() {
            stdin.write_all(text.as_bytes()).await?;
        }
        child.wait_with_output().await
    })
    .await
    .map_err(|_| anyhow::anyhow!("`t3 thread send` gave no answer"))??;
    eprintln!(
        "agent-fleet host: chat: `t3 thread send` ended {} ms after the look",
        looked.elapsed().as_millis()
    );
    if !out.status.success() {
        bail!(
            "`t3 thread send` failed: {}",
            crate::cmdline::tail_bytes(&String::from_utf8_lossy(&out.stderr), 400)
        );
    }
    let until = Instant::now() + SHOWN_LIMIT;
    loop {
        if let Ok(messages) = within_limit(server.transcript(thread)).await
            && times_shown(&messages, text) > before
        {
            return Ok(json!({ "saw_state": "working" }));
        }
        if Instant::now() >= until {
            bail!("sent, and the chat's messages do not show it");
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
}

/// Why the coordinator's chat could not be read: a person helps each in another way.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Away {
    /// No connection to its server, or no answer in time.
    Silent,
    /// The server answered and refused, or there is no token to ask it with.
    Refused,
    /// A question in the chat has been open for long: nothing is sent into it meanwhile.
    Question,
    /// The chat a move has just started asks the person before it has taken the role.
    NewChat,
    /// The chat a move has just started refused its first request and rests.
    NewRefused,
    /// A message waits unrun in the chat for long: nothing is sent into it meanwhile.
    Queued,
    /// The `t3` program was not found, so nothing can be sent.
    NoCommand,
}

/// What one look at the chat a move has started found.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Look {
    /// It is at work or has claimed, or it cannot be read.
    Unknown,
    /// T3 Code has it and has begun no turn of it.
    NotBegun,
    Asks,
    /// A turn of it began, and it is at rest with nothing open and no claim.
    Rests,
}

/// The chat a move has started, as the looks tell it until it is seated.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum NewChat {
    /// No new chat is known, or it is at work, or it cannot be read.
    #[default]
    Unknown,
    NotBegun {
        since: Instant,
    },
    Asks,
    Rests {
        since: Instant,
    },
}

impl NewChat {
    /// The one table: what a look at `now` makes of it. `None`: refused, as a chat that asked or
    /// stopped has begun, and a look that says otherwise is a late one.
    fn next(self, look: Look, now: Instant) -> Option<NewChat> {
        match (self, look) {
            (NewChat::Asks | NewChat::Rests { .. }, Look::NotBegun) => None,
            (NewChat::NotBegun { .. }, Look::NotBegun) | (NewChat::Rests { .. }, Look::Rests) => {
                Some(self)
            }
            (_, Look::NotBegun) => Some(NewChat::NotBegun { since: now }),
            (_, Look::Rests) => Some(NewChat::Rests { since: now }),
            (_, Look::Asks) => Some(NewChat::Asks),
            (_, Look::Unknown) => Some(NewChat::Unknown),
        }
    }
}

/// What holds the chat of a move up, once it has for [`HELD_UP_AFTER`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum HeldUp {
    /// Its first turn has not begun: it is waited for.
    NotBegun,
    /// It stopped before it took its place: a person is needed.
    Stopped,
}

/// How long the new chat rests before its request counts as refused, or stands before it is said
/// not to have begun: with a host's passes, a person hears of it within a minute.
const HELD_UP_AFTER: Duration = Duration::from_secs(if cfg!(test) { 0 } else { 20 });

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
    /// When a look last found the chat not proved idle, and what it found.
    busy: Mutex<Option<(Instant, Question)>>,
    /// Since when the chat has waited for the person.
    asked: Mutex<Option<Instant>>,
    /// Since when a queued message has held the tells up.
    queued: Mutex<Option<Instant>>,
    /// The chat of the move under way, with the move's attempt.
    new: Mutex<(String, NewChat)>,
    /// A send was due and there was no `t3` to do it with.
    no_t3: std::sync::atomic::AtomicBool,
    /// The `t3` program a test gives, by its full path.
    #[cfg(test)]
    t3_program: Mutex<Option<PathBuf>>,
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
                busy: Mutex::new(None),
                asked: Mutex::new(None),
                queued: Mutex::new(None),
                new: Default::default(),
                no_t3: Default::default(),
                #[cfg(test)]
                t3_program: Mutex::new(None),
                away_after: Mutex::new(AWAY_AFTER),
                feed: OnceLock::new(),
                file_wrong: Said::default(),
                server_wrong: Said::default(),
                twice: Said::default(),
            }),
        }
    }

    /// Whether a move to the chat server of `place` can be made from here: its `t3` program is
    /// there, and its threads can be listed and read with the token.
    pub(crate) async fn ready(&self, place: &Place) -> Result<()> {
        if self.seat.t3_program().is_none() {
            bail!("no `t3` program: T3 Code puts it in ~/.local/bin at its first start");
        }
        let t3 = self.seat.server(place)?;
        within_limit(t3.thread_status("mcp:none"))
            .await
            .context("T3 Code did not answer")?;
        Ok(())
    }

    /// Whether this host itself lists `thread` at the chat server of `place`.
    pub(crate) async fn has_thread(&self, place: &Place, thread: &str) -> bool {
        let Ok(t3) = self.seat.server(place) else {
            return false;
        };
        matches!(within_limit(t3.thread_status(thread)).await, Ok(Some(_)))
    }

    pub(crate) fn t3_program(&self) -> Option<PathBuf> {
        self.seat.t3_program()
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
            return self.seat.call(method, &p).await;
        }
        if let Some(pane) = target.filter(|t| t.starts_with(taken::PANE)) {
            return self.taken_call(method, pane, &p).await;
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

    /// A taken chat has its state and takes a line. No caller reads it: a person's words are
    /// read only to see that a line arrived (`chat_messages`, `send_into`).
    async fn taken_call(&self, method: &str, pane: &str, p: &Value) -> Result<Value> {
        match method {
            "agent.prompt" => {
                self.send_taken(pane, p["text"].as_str().unwrap_or_default())
                    .await
            }
            "agent.get" => match self.taken.panes().await.get(pane) {
                Some(p) => Ok(json!({ "agent": info(pane, p, self.taken.thread(pane)) })),
                None => Err(NotTaken(format!("pane_not_found: {pane}")).into()),
            },
            "pane.process_info" => bail!("unknown_method: a T3 Code chat has no process"),
            _ => Err(NotTaken(format!(
                "unknown_method: {method} on a chat taken in from T3 Code, which is only written to"
            ))
            .into()),
        }
    }

    async fn send_taken(&self, pane: &str, text: &str) -> Result<Value> {
        let not_taken = |why: &str| anyhow::Error::from(NotTaken(why.to_string()));
        let Some(t3) = self.seat.t3_program() else {
            return Err(not_taken("no `t3` program found"));
        };
        let Some((chat, server)) = self.taken.at(pane) else {
            return Err(not_taken("the chat is not in the fleet"));
        };
        // A chat given back under the send gets nothing.
        let still = || {
            self.taken
                .at(pane)
                .is_some_and(|(c, _)| c.thread == chat.thread)
        };
        send_into(&t3, &server, &chat.thread, text, still).await
    }

    /// The messages of a taken chat, to see whether a line of the fleet's is among them.
    pub(super) async fn chat_messages(&self, pane: &str) -> Option<String> {
        let (chat, server) = self.taken.at(pane)?;
        within_limit(server.transcript(&chat.thread)).await.ok()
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

    /// `Mux::question`. A chat is never said to be clear unless its own side was asked; every
    /// other pane is the agents' side's.
    pub(super) async fn question(&self, pane: &str) -> Question {
        if pane == SEAT_PANE {
            return self.seat.question().await;
        }
        if pane.starts_with(taken::PANE) {
            return match self.taken.at(pane) {
                Some((chat, server)) => look(&server, &chat.thread).await,
                None => Question::Unread,
            };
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
        let after = *self.seat.away_after.lock().unwrap();
        let long = |since: Instant| since.elapsed() >= after;
        if let Some((since, why)) = unread
            && long(since)
        {
            return Some(why);
        }
        if self.seat.new.lock().unwrap().1 == NewChat::Asks {
            // No time to wait out: the move stands still until the person says yes.
            return Some(Away::NewChat);
        }
        if self.new_held_up() == Some(HeldUp::Stopped) {
            return Some(Away::NewRefused);
        }
        if self.seat.asked.lock().unwrap().is_some_and(long) {
            return Some(Away::Question);
        }
        if self.seat.queued.lock().unwrap().is_some_and(long) {
            return Some(Away::Queued);
        }
        let no_t3 = self.seat.no_t3.load(std::sync::atomic::Ordering::Relaxed);
        no_t3.then_some(Away::NoCommand)
    }

    /// What holds the chat of a move under way up, for long enough that no turn or request is on
    /// its way.
    pub(crate) fn new_held_up(&self) -> Option<HeldUp> {
        let (attempt, chat) = self.seat.new.lock().unwrap().clone();
        let (since, held_up) = match chat {
            NewChat::NotBegun { since } => (since, HeldUp::NotBegun),
            NewChat::Rests { since } => (since, HeldUp::Stopped),
            NewChat::Unknown | NewChat::Asks => return None,
        };
        // The seat now: the last look may be older than the claim or the way back.
        let stands = matches!(crate::seat::read(&self.seat.data_dir), Read::Seat(s)
            if s.attempt == attempt && matches!(s.at, At::Starting { .. }));
        (stands && since.elapsed() >= HELD_UP_AFTER).then_some(held_up)
    }

    /// The program as a line in the chat names it: a chat started by a person has no
    /// `AGENT_FLEET_INSTANCE`, so a named fleet's is said.
    pub(super) fn command(&self) -> String {
        match self.seat.instance.as_str() {
            crate::client::DEFAULT_INSTANCE => "agent-fleet".into(),
            name => format!("agent-fleet --instance {}", crate::cmdline::sh_quote(name)),
        }
    }

    #[cfg(test)]
    pub(super) fn give_t3(&self, program: PathBuf) {
        *self.seat.t3_program.lock().unwrap() = Some(program);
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
        let chat = self.chat();
        let looked = match chat {
            None => self.new_chat().await,
            Some(_) => None,
        };
        self.note_new(looked);
        let Some((place, thread)) = chat else {
            *self.unread.lock().unwrap() = None;
            *self.asked.lock().unwrap() = None;
            *self.queued.lock().unwrap() = None;
            self.no_t3
                .store(false, std::sync::atomic::Ordering::Relaxed);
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
        {
            let mut asked = self.asked.lock().unwrap();
            *asked = match status {
                Ok(Some("blocked")) => asked.or_else(|| Some(Instant::now())),
                _ => None,
            };
        }
        // A queued message's time ends here: no tell may be due, and then nothing else asks
        // again. A chat at work runs what is queued.
        let held = self.queued.lock().unwrap().is_some();
        if matches!(status, Ok(Some("working"))) {
            *self.queued.lock().unwrap() = None;
        } else if held {
            self.question().await;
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

    /// Takes a look at the new chat of an attempt into account; `None`: there is no such chat.
    /// Another attempt's chat starts from nothing known.
    fn note_new(&self, looked: Option<(String, Look)>) {
        let mut new = self.new.lock().unwrap();
        let Some((attempt, look)) = looked else {
            *new = Default::default();
            return;
        };
        // A look takes seconds: one of a move that ended meanwhile says nothing of the next.
        if !matches!(crate::seat::read(&self.data_dir), Read::Seat(s) if s.attempt == attempt) {
            return;
        }
        if new.0 != attempt {
            *new = (attempt, NewChat::Unknown);
        }
        if let Some(next) = new.1.next(look, Instant::now()) {
            new.1 = next;
        }
    }

    /// What the chat a move has started does, while it is not yet seated and so not listed, with
    /// the move's attempt.
    async fn new_chat(&self) -> Option<(String, Look)> {
        let starting = self
            .beside
            .then(|| crate::seat::starting(&self.data_dir, &self.session));
        let (attempt, place, thread) = starting.flatten()?;
        let look = self.look_at_new(&place, &thread).await;
        Some((attempt, look))
    }

    /// The first thing the new chat runs is the claim: at rest after a turn, with nothing open
    /// and no claim made, it stopped short of it.
    async fn look_at_new(&self, place: &Place, thread: &str) -> Look {
        let Ok(t3) = self.server(place) else {
            return Look::Unknown;
        };
        let begun = match within_limit(t3.first_turn(thread)).await {
            Ok(Some(("blocked", _))) => return Look::Asks,
            Ok(Some((_, begun))) => begun,
            // Not known: the look below asks again.
            _ => true,
        };
        let claimed = match crate::seat::read(&self.data_dir) {
            Read::Seat(s) => crate::seat::claimed(&self.data_dir, &s.attempt).is_some(),
            _ => true,
        };
        match begun {
            _ if claimed => Look::Unknown,
            false => Look::NotBegun,
            true if look(&t3, thread).await == Question::Clear => Look::Rests,
            true => Look::Unknown,
        }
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

    /// The seated chat with the attempt that seated it.
    fn seated(&self) -> Option<(String, Place, String)> {
        match crate::seat::read(&self.data_dir) {
            Read::Seat(s) => match s.at {
                At::Seated { place, thread } if place.session == self.session => {
                    Some((s.attempt, place, thread))
                }
                _ => None,
            },
            _ => None,
        }
    }

    /// Whether the chat can take a line. A look lists every thread, and every pass of the
    /// delivery loop asks: an answer that sends nothing stands for some seconds. `Clear` is
    /// never kept, as the send hangs on it.
    async fn question(&self) -> Question {
        let Some((_, place, thread)) = self.seated() else {
            return Question::Unread;
        };
        if let Some((at, found)) = *self.busy.lock().unwrap()
            && at.elapsed() < BUSY_HOLDS
        {
            return found;
        }
        let Ok(t3) = self.server(&place) else {
            return Question::Unread;
        };
        let found = look(&t3, &thread).await;
        {
            let mut queued = self.queued.lock().unwrap();
            *queued = (found == Question::Queued).then(|| queued.unwrap_or_else(Instant::now));
        }
        *self.busy.lock().unwrap() = (found != Question::Clear).then(|| (Instant::now(), found));
        found
    }

    fn t3_program(&self) -> Option<PathBuf> {
        #[cfg(test)]
        return self.t3_program.lock().unwrap().clone();
        #[cfg(not(test))]
        find_t3()
    }

    /// Sends `text` to the seated chat and waits until its messages show it. `NotTaken` says
    /// nothing was sent; any other error leaves it unknown.
    async fn send(&self, text: &str) -> Result<Value> {
        let not_taken = |why: &str| anyhow::Error::from(NotTaken(why.to_string()));
        let Some(t3) = self.t3_program() else {
            self.no_t3.store(true, std::sync::atomic::Ordering::Relaxed);
            return Err(not_taken("no `t3` program found"));
        };
        self.no_t3
            .store(false, std::sync::atomic::Ordering::Relaxed);
        let Some((attempt, place, thread)) = self.seated() else {
            return Err(not_taken("no chat is seated"));
        };
        let server = self.server(&place)?;
        // Read again, right before the send: after a move back nothing goes into the old chat.
        let still = || {
            self.seated()
                .is_some_and(|(a, _, t)| a == attempt && t == thread)
        };
        send_into(&t3, &server, &thread, text, still).await
    }

    async fn call(&self, method: &str, p: &Value) -> Result<Value> {
        match method {
            "agent.prompt" => {
                self.send(p["text"].as_str().unwrap_or_default()).await
            }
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
                "unknown_method: {method} on the coordinator's chat, which is only read and written to"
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

/// How long a look that found the chat busy, or could not tell, is not made again.
#[cfg(not(test))]
const BUSY_HOLDS: Duration = Duration::from_secs(5);
#[cfg(test)]
const BUSY_HOLDS: Duration = Duration::ZERO;

/// Whether a text sent now would start the chat's next turn (`T3Code::idle_proved`).
async fn look(server: &T3Code, thread: &str) -> Question {
    tokio::time::timeout(LOOK_LIMIT, server.idle_proved(thread))
        .await
        .unwrap_or(Question::Unread)
}

/// The one way a line goes into a chat: its messages are counted, the look comes last, and
/// `still` says right before the send that this is the chat to write to. `NotTaken` says
/// nothing was sent; any other error leaves it unknown.
async fn send_into(
    t3: &std::path::Path,
    server: &T3Code,
    thread: &str,
    text: &str,
    still: impl Fn() -> bool,
) -> Result<Value> {
    let not_taken = |why: &str| anyhow::Error::from(NotTaken(why.to_string()));
    let before = times_shown(&within_limit(server.transcript(thread)).await?, text);
    if look(server, thread).await != Question::Clear {
        return Err(not_taken("the chat is not proved idle"));
    }
    let looked = Instant::now();
    if !still() {
        return Err(not_taken("the chat to write to changed"));
    }
    send_line(t3, server, thread, text, before, looked).await
}

/// The most the look before a send may take: it is three calls, and nothing is listed with it.
const LOOK_LIMIT: Duration = Duration::from_secs(if cfg!(test) { 10 } else { 4 });

pub(super) async fn within_limit<T>(asked: impl Future<Output = Result<T>>) -> Result<T> {
    tokio::time::timeout(LIMIT, asked)
        .await
        .unwrap_or_else(|_| Err(NoAnswer.into()))
}

/// Whether the chat `thread` of `place` is at work or waits for the person, for a command that
/// has no port of its own. False when its server does not answer.
pub(crate) async fn chat_at_work(data_dir: &std::path::Path, place: &Place, thread: &str) -> bool {
    let settings = T3Settings {
        url: place.url.clone(),
        token_file: place.token_file.clone(),
        project: String::new(),
        data_dir: data_dir.to_path_buf(),
    };
    let Ok(t3) = T3Code::new(settings, "") else {
        return false;
    };
    tokio::time::timeout(LOOK_LIMIT, t3.at_work(thread))
        .await
        .unwrap_or(false)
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

    #[test]
    fn a_new_chat_that_began_is_not_taken_back_to_one_that_has_not() {
        let (then, now) = (Instant::now(), Instant::now() + Duration::from_secs(9));
        let not_begun = |since| NewChat::NotBegun { since };
        let rests = |since| NewChat::Rests { since };
        for (from, look, to) in [
            (NewChat::Unknown, Look::NotBegun, Some(not_begun(now))),
            (NewChat::Unknown, Look::Rests, Some(rests(now))),
            // The time counts from the first look that found it so.
            (not_begun(then), Look::NotBegun, Some(not_begun(then))),
            (rests(then), Look::Rests, Some(rests(then))),
            // It began and stopped between two looks: the stop has its own time.
            (not_begun(then), Look::Rests, Some(rests(now))),
            (not_begun(then), Look::Asks, Some(NewChat::Asks)),
            (not_begun(then), Look::Unknown, Some(NewChat::Unknown)),
            (rests(then), Look::Asks, Some(NewChat::Asks)),
            (NewChat::Asks, Look::Rests, Some(rests(now))),
            (NewChat::Asks, Look::NotBegun, None),
            (rests(then), Look::NotBegun, None),
        ] {
            assert_eq!(from.next(look, now), to, "{from:?} {look:?}");
        }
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

    #[tokio::test]
    async fn a_chat_at_work_or_in_a_question_is_told_from_one_that_does_not_answer() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("tok"), "tok\n").unwrap();
        for (status, asks, pending, busy) in [
            ("completed", false, 0, false),
            ("running", false, 0, true),
            ("completed", true, 0, true),
            ("completed", false, 1, true),
        ] {
            let thread = json!({ "threadId": "th", "status": status,
                "waitingForInput": asks, "pendingRequestCount": pending });
            let (url, _) = serve(move |tool, _| {
                Some(match tool {
                    "t3_thread_list" => json!({ "threads": [thread.clone()] }),
                    _ => json!({ "thread": thread.clone() }),
                })
            })
            .await;
            let place = Place {
                session: "s".into(),
                program: "claude".into(),
                url,
                token_file: dir.path().join("tok"),
            };
            let got = chat_at_work(dir.path(), &place, "th").await;
            assert_eq!(got, busy, "{status} {asks} {pending}");
        }
        let silent = Place {
            session: "s".into(),
            program: "claude".into(),
            url: "http://127.0.0.1:1".into(),
            token_file: dir.path().join("tok"),
        };
        assert!(!chat_at_work(dir.path(), &silent, "th").await);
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
