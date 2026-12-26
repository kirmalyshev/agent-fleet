//! Two places behind one port (#2227): the agents' multiplexer as it is, and the coordinator's
//! seat (`crate::seat`), a T3 Code chat, which is one more pane. Built only for a host that
//! finds a seat file at its start; without one the port is the multiplexer itself. The chats
//! taken in from T3 Code (`taken.rs`, #2193) are more panes of the same port.
//!
//! **A side that does not answer removes nothing.** While the file says `seated` the chat's pane
//! is listed: with T3 Code closed its state is `unknown`, never gone. It goes when T3 Code says
//! the chat is archived, or the file leaves `seated`. Its pane id stays the same from one chat
//! to the next; the chat's id is its session.
//!
//! The one thing done to the chat is to send it a line, with `t3 thread send` (the MCP token
//! may not write to a chat with full access), and only while it is proved idle: a text sent
//! into an open question answers it. Every other method that would change its pane is refused.

use std::path::PathBuf;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use anyhow::{Result, bail};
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

/// The `t3` program, found once: a host run as a service has a short `PATH` (#1901).
#[cfg(not(test))]
fn find_t3() -> Option<PathBuf> {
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
        "agent-fleet host: seat: `t3 thread send` ended {} ms after the look",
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
    /// The `t3` program was not found, so nothing can be sent.
    NoCommand,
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
    /// Since when the chat has waited for the person.
    asked: Mutex<Option<Instant>>,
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
                asked: Mutex::new(None),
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

    /// The methods that name one pane go to the side that has it; the list is both.
    pub(super) async fn call(&self, method: &str, p: Value) -> Result<Value> {
        let target = p["target"].as_str().or_else(|| p["pane_id"].as_str());
        if target == Some(SEAT_PANE) {
            return self.seat.call(method, &p).await;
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
        if self.seat.asked.lock().unwrap().is_some_and(long) {
            return Some(Away::Question);
        }
        let no_t3 = self.seat.no_t3.load(std::sync::atomic::Ordering::Relaxed);
        no_t3.then_some(Away::NoCommand)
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

    /// `Mux::question` of the chat: `Clear` only when it is proved idle.
    pub(super) async fn question(&self) -> Question {
        self.seat.question().await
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
            *self.asked.lock().unwrap() = None;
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

    async fn question(&self) -> Question {
        let Some((_, place, thread)) = self.seated() else {
            return Question::Unread;
        };
        let Ok(t3) = self.server(&place) else {
            return Question::Unread;
        };
        tokio::time::timeout(LOOK_LIMIT, t3.idle_proved(&thread))
            .await
            .unwrap_or(Question::Unread)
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
        let before = times_shown(&within_limit(server.transcript(&thread)).await?, text);
        // The look comes last: only the send follows it.
        if self.question().await != Question::Clear {
            return Err(not_taken("the chat is not proved idle"));
        }
        let looked = Instant::now();
        // Read again, right before the send: after a move back nothing goes into the old chat.
        if self
            .seated()
            .is_none_or(|(a, _, t)| a != attempt || t != thread)
        {
            return Err(not_taken("the seat changed"));
        }
        send_line(&t3, &server, &thread, text, before, looked).await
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

/// The most the look before a send may take: it is two calls, and nothing is listed with it.
const LOOK_LIMIT: Duration = Duration::from_secs(if cfg!(test) { 10 } else { 4 });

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
}
