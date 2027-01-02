//! #3239: a sealed host's tick hands what it writes to the host, which posts it. The token stays
//! in the host: the tick runs the user's own program file, which agents can rewrite.
//!
//! The way is one end of a socket pair, given as the child's stdin. Each event is one line of
//! JSON, each answered with one before the next is sent. Only a host that holds a sealed token
//! gives it; every other tick, and one of an older program, writes with its own token file.

use std::os::fd::OwnedFd;
use std::os::unix::net::UnixStream as StdStream;
use std::sync::OnceLock;
use std::time::Duration;

use anyhow::{Context as _, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixStream;
use tokio::sync::Mutex;

use crate::event::{Actor, COORDINATOR, Envelope, Known, MsgSent, TellKind};
use crate::host::{Host, PublishOutcome};

/// Says to the child that its stdin is the way to its host. No secret: it opens nothing.
const VAR: &str = "AGENT_FLEET_TICK_STDIN";
/// The longest line, and the most events of one tick. A `TICK` has at most 12,000 characters, and
/// a machine's first tick writes a `pr.state` for each open PR.
const MAX_LINE: u64 = 256 * 1024;
const MAX_EVENTS: usize = 2000;
/// How long the child waits for one answer: longer than the host's own post takes.
const ANSWER: Duration = Duration::from_secs(60);

/// The kinds of tell a tick writes to agents; `TICK` goes to the coordinator, and `pr.state` is
/// its only other event. A test reads the tick's code for a kind that is not here.
const TO_AGENTS: [TellKind; 5] = [
    TellKind::Checks,
    TellKind::Changes,
    TellKind::Merged,
    TellKind::Report,
    TellKind::Info,
];

#[derive(Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Answer {
    /// In the log or in the host's spool, in the words the tick prints.
    Written(String),
    /// The hub's 409: the fleet moved on.
    Conflict(String),
    Refused(String),
}

/// Why the host does not post `e` for its tick; `None` when it does. `hears`: whether the fleet
/// has the receiver.
fn refusal(e: &Envelope<Known>, me: &Actor, hears: impl Fn(&MsgSent) -> bool) -> Option<String> {
    if e.actor != *me {
        return Some(format!(
            "a tick of {} may not write as {}",
            me.id, e.actor.id
        ));
    }
    let m = match &e.body {
        Known::PrState(_) => return None,
        Known::MsgSent(m) => m,
        other => return Some(format!("a tick writes no {}", other.type_name())),
    };
    let receiver = match TellKind::parse(&m.kind) {
        TellKind::Tick => m.to == COORDINATOR,
        kind if TO_AGENTS.contains(&kind) => hears(m),
        _ => return Some(format!("a tick sends no {}", m.kind)),
    };
    if !receiver {
        return Some(format!("a tick sends no {} to {}", m.kind, m.to));
    }
    if !m.closes.is_empty() || m.group.is_some() || m.answer_by.is_some() {
        return Some("a tick's tell closes nothing, is to no group and asks no answer".into());
    }
    None
}

/// Whether `m` is to somebody a tick tells: an agent of the fleet, or who led or merged the ended
/// PR it is about (`State::hears_late`).
fn hears(s: &crate::state::State, m: &MsgSent) -> bool {
    s.knows_agent(&m.to, chrono::Utc::now())
        || matches!(s.prs.get(&m.reference), Some(crate::pr_lifecycle::PrLifecycle::Ended(end))
            if [&end.lead, &end.merged_by].into_iter().flatten().any(|who| *who == m.to))
}

/// Runs `cmd`, a tick, for at most `limit`, and posts what it hands over while it runs.
pub(super) async fn run(
    host: &Host,
    mut cmd: tokio::process::Command,
    limit: Duration,
) -> Result<std::process::Output> {
    let (ours, theirs) = StdStream::pair().context("a socket pair for the tick")?;
    ours.set_nonblocking(true)?;
    let ours = UnixStream::from_std(ours)?;
    cmd.env(VAR, "1");
    let child = crate::kill::limited_fed(cmd, OwnedFd::from(theirs).into(), limit);
    tokio::pin!(child);
    tokio::select! {
        // Each event is answered before the tick goes on, so none is left when it ends.
        out = &mut child => return out,
        () = serve(host, ours) => {}
    }
    child.await
}

/// Answers each line of `way` until it closes or breaks a limit.
async fn serve(host: &Host, way: UnixStream) {
    let (read, mut write) = way.into_split();
    let mut read = BufReader::new(read);
    for n in 0.. {
        let mut line = Vec::new();
        match (&mut read)
            .take(MAX_LINE)
            .read_until(b'\n', &mut line)
            .await
        {
            Ok(0) | Err(_) => return,
            Ok(_) => {}
        }
        let whole = line.ends_with(b"\n");
        let answer = if !whole {
            Answer::Refused(format!("an event of a tick has at most {MAX_LINE} bytes"))
        } else if n >= MAX_EVENTS {
            Answer::Refused(format!("a tick writes at most {MAX_EVENTS} events"))
        } else {
            post(host, &line).await
        };
        if let Answer::Refused(why) = &answer {
            eprintln!("agent-fleet host: coordinator tick: not written: {why}");
        }
        let mut line = serde_json::to_vec(&answer).expect("an answer is JSON");
        line.push(b'\n');
        if write.write_all(&line).await.is_err() || !whole || n >= MAX_EVENTS {
            return;
        }
    }
}

/// Posts one event as the host's own.
async fn post(host: &Host, line: &[u8]) -> Answer {
    let e = match serde_json::from_slice(line)
        .map_err(|e| e.to_string())
        .and_then(|raw| crate::event::parse_strict(&raw).map_err(|e| format!("{e:?}")))
    {
        Ok(e) => e,
        Err(e) => {
            return Answer::Refused(format!("no event: {}", crate::cmdline::without_quoted(&e)));
        }
    };
    let view = match host.view() {
        Ok(view) => view,
        Err(e) => return Answer::Refused(format!("the host's own record: {e:#}")),
    };
    if let Some(why) = refusal(&e, &host.actor(), |m| hears(&view.state, m)) {
        return Answer::Refused(why);
    }
    drop(view);
    let said = format!("{} {}", e.body.type_name(), e.id);
    match host.publish_outcome(e).await {
        PublishOutcome::Written { spooled: false } => Answer::Written(said),
        PublishOutcome::Written { spooled: true } => Answer::Written(format!("{said} spooled")),
        PublishOutcome::Refused(why) if why.starts_with("hub refused (409") => {
            Answer::Conflict(why)
        }
        PublishOutcome::Refused(why) | PublishOutcome::Unwritten(why) => Answer::Refused(why),
    }
}

/// The child's end.
pub struct ToHost(Mutex<Option<StdStream>>);

static HOST: OnceLock<ToHost> = OnceLock::new();

/// The host that posts for this tick, if one does.
pub fn host() -> Option<&'static ToHost> {
    HOST.get()
}

/// In a tick a sealed host started: hides this process, then takes its stdin for the events, so
/// that nothing it starts inherits it. Anywhere else it does nothing.
///
/// # Safety
/// Changes the environment: no other thread may run yet.
pub unsafe fn take() {
    if std::env::var_os(VAR).is_none() {
        return;
    }
    crate::hostseal::hide();
    // SAFETY: the caller's word.
    unsafe { std::env::remove_var(VAR) };
    if let Some(way) = way_from_stdin() {
        let _ = HOST.set(ToHost(Mutex::new(Some(way))));
    }
}

/// Stdin as a descriptor of this process alone, with `/dev/null` in its place. `None` when it is
/// no unix socket.
fn way_from_stdin() -> Option<StdStream> {
    let way = rustix::io::fcntl_dupfd_cloexec(std::io::stdin(), 3).ok()?;
    let way = StdStream::from(way);
    way.local_addr().ok()?;
    let nothing = std::fs::File::open("/dev/null").ok()?;
    rustix::stdio::dup2_stdin(&nothing).ok()?;
    way.set_nonblocking(true).ok()?;
    Some(way)
}

impl ToHost {
    /// Hands `e` to the host: what it printed of it, or why it is not written.
    pub async fn write(&self, e: &Envelope<Known>) -> Result<String> {
        let mut way = self.0.lock().await;
        // Kept only after a whole answer: a late one would be taken for the next event's.
        let Some(stream) = way.take() else {
            bail!("the host takes no more events of this tick");
        };
        let mut stream = BufReader::new(UnixStream::from_std(stream)?);
        let answer = tokio::time::timeout(ANSWER, ask(&mut stream, e))
            .await
            .context("the host gave no answer")??;
        *way = Some(stream.into_inner().into_std()?);
        match answer {
            Answer::Written(said) => Ok(said),
            Answer::Conflict(message) => Err(crate::client::Refused {
                status: reqwest::StatusCode::CONFLICT,
                message,
            }
            .into()),
            Answer::Refused(why) => bail!("the host refused: {why}"),
        }
    }
}

async fn ask(way: &mut BufReader<UnixStream>, e: &Envelope<Known>) -> Result<Answer> {
    let mut line = serde_json::to_vec(e)?;
    line.push(b'\n');
    ensure!(
        line.len() as u64 <= MAX_LINE,
        "an event of a tick has at most {MAX_LINE} bytes"
    );
    way.write_all(&line).await.context("hand to the host")?;
    let mut answer = String::new();
    let read = way.take(MAX_LINE).read_line(&mut answer).await;
    ensure!(read.context("the host's answer")? > 0, "the host went away");
    serde_json::from_str(&answer).context("the host's answer")
}

#[cfg(test)]
mod tests;
