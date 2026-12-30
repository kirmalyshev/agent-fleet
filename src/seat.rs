//! The coordinator's seat (#2227): where the coordinator sits when it is not in the host's own
//! multiplexer. One file in the data dir holds the state of its move into a T3 Code chat; no
//! file means it sits where it always did. A key of `fleet.toml` would not do: an older binary
//! refuses a key it does not know.
//!
//! `coordinator move` writes the first state after the person's yes; the running host writes
//! every later one (`crate::seat_move`), by the one table of [`At::can_become`], and removes
//! the file once the coordinator holds the role at home again: no file and `home` read the
//! same. What is due in each state, also for a host that starts in it:
//!
//! | state | the chat in the host's list | what is due |
//! | --- | --- | --- |
//! | `home` | no | nothing |
//! | `agreed` | no | old coordinator still up: `home`; proved ended: `old_ended` |
//! | `old_ended` | no | `starting`, or `returning` |
//! | `starting` | no | `seated` once the chat claims with `word`, else `returning` |
//! | `seated` | yes | nothing |
//! | `returning` | no | a coordinator in the multiplexer, then `home` |
//!
//! The port reads the file at each listing, so a running host follows the move with no restart.

use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

const FILE: &str = "coordinator-seat.json";
/// The newest file this build reads.
const VERSION: u32 = 1;

/// The chat's side of a move: what a host needs to read it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Place {
    /// The host session whose coordinator this is, as in its agent id.
    pub session: String,
    /// The agent program the chat runs.
    pub program: String,
    /// The T3 Code server, `http://127.0.0.1:<port>`.
    pub url: String,
    /// A file holding its MCP bearer token.
    pub token_file: PathBuf,
}

/// Where a move is.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub(crate) enum At {
    Home,
    Agreed(Place),
    OldEnded(Place),
    Starting {
        #[serde(flatten)]
        place: Place,
        /// The attempt's one-time word, which the chat claims the role with.
        word: String,
    },
    Seated {
        #[serde(flatten)]
        place: Place,
        thread: String,
    },
    Returning {
        #[serde(flatten)]
        place: Place,
        /// The chat to tell the person to archive, when one was started.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        thread: Option<String>,
    },
}

impl At {
    /// The moves a writer may make.
    fn can_become(&self, to: &At) -> bool {
        use At::*;
        matches!(
            (self, to),
            (Home, Agreed(_))
                | (Agreed(_), OldEnded(_) | Home)
                // `Home`: the old one runs again, so nothing is started beside it (#2409).
                | (OldEnded(_), Starting { .. } | Returning { .. } | Home)
                | (Starting { .. }, Seated { .. } | Returning { .. })
                | (Seated { .. }, Returning { .. })
                | (Returning { .. }, Home)
        )
    }
}

/// The file.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Seat {
    pub version: u32,
    /// The move this is, an id that never comes back, so a late writer of an earlier move is
    /// refused also after the file was removed and written again.
    pub attempt: String,
    #[serde(flatten)]
    pub at: At,
}

impl Seat {
    /// The first write of a move: the person said yes, under a new attempt.
    pub(crate) fn begin(place: Place) -> Seat {
        Seat {
            version: VERSION,
            attempt: ulid::Ulid::new().to_string(),
            at: At::Agreed(place),
        }
    }

    /// This seat moved to `to` by a writer of `attempt`, if the table lists the move. Leaving
    /// `home` is [`Seat::begin`], under a new id.
    pub(crate) fn advance(&self, attempt: &str, to: At) -> Result<Seat> {
        if attempt != self.attempt {
            bail!("seat: attempt {attempt} is over, it is {}", self.attempt);
        }
        if !self.at.can_become(&to) {
            bail!("seat: may not go from {:?} to {to:?}", self.at);
        }
        if self.at == At::Home {
            bail!("seat: a move out of `home` begins a new attempt");
        }
        Ok(Seat {
            version: VERSION,
            attempt: attempt.to_string(),
            at: to,
        })
    }
}

/// What the data dir says.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Read {
    Missing,
    Seat(Seat),
    /// Broken, or written by a newer build: not the same as no file.
    Unreadable(String),
}

pub(crate) fn path(data_dir: &Path) -> PathBuf {
    data_dir.join(FILE)
}

pub(crate) fn read(data_dir: &Path) -> Read {
    let path = path(data_dir);
    let unreadable = |why: String| Read::Unreadable(format!("{}: {why}", path.display()));
    let text = match std::fs::read_to_string(&path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Read::Missing,
        Err(e) => return unreadable(e.to_string()),
    };
    let value: serde_json::Value = match serde_json::from_str(&text) {
        Ok(v) => v,
        Err(e) => return unreadable(e.to_string()),
    };
    // The version first: a newer file may have a shape this build would call broken.
    if let Some(v) = value["version"].as_u64()
        && v > u64::from(VERSION)
    {
        return unreadable(format!("version {v}, this build reads up to {VERSION}"));
    }
    match serde_json::from_value(value) {
        Ok(seat) => Read::Seat(seat),
        Err(e) => unreadable(e.to_string()),
    }
}

const LOCK: &str = "coordinator-seat.lock";
const CLAIM: &str = "coordinator-claim.json";
/// The token the host reads the chat with, and the id T3 Code ends it by.
pub(crate) const TOKEN: &str = "coordinator-t3.token";
pub(crate) const SESSION: &str = "coordinator-t3.session";
const HOOKED: &str = "coordinator-hook.json";
/// The chat the host launched: it is known where no hook ran in it, as when its turn failed.
const LAUNCHED: &str = "coordinator-launched.json";

/// Taken by whoever writes the first state of a move, and by whoever starts a coordinator after
/// a crash (#2215): each reads what the other wrote before it writes its own.
pub(crate) fn lock(data_dir: &Path) -> Result<crate::lock::Held> {
    crate::lock::lock_blocking(&data_dir.join(LOCK))
}

/// The id of the session that may act, for one launch: no secret, kept until it is ended.
pub(crate) const LAUNCH: &str = "coordinator-t3.launch";

/// A token for the fleet's own calls to T3 Code with `scopes`, and the id that ends it, within
/// `limit`. With `ttl` it ends by itself too. The token is only ever read from `t3`'s output.
pub(crate) async fn issue(
    t3: &Path,
    limit: std::time::Duration,
    scopes: &[&str],
    ttl: Option<&str>,
) -> Result<(String, String)> {
    let mut command = tokio::process::Command::new(t3);
    command.args([
        "auth",
        "session",
        "issue",
        "--subject",
        "mcp-client",
        "--json",
    ]);
    for scope in scopes {
        command.args(["--scope", scope]);
    }
    if let Some(ttl) = ttl {
        command.args(["--ttl", ttl]);
    }
    command
        .stdin(std::process::Stdio::null())
        .kill_on_drop(true);
    let out = tokio::time::timeout(limit, command.output())
        .await
        .map_err(|_| {
            anyhow::anyhow!(
                "`t3 auth session issue` did not end in {}s: nothing was moved",
                limit.as_secs()
            )
        })?
        .with_context(|| format!("start {}", t3.display()))?;
    if !out.status.success() {
        anyhow::bail!(
            "`t3` gave no token: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    // Not the parse error: its text could hold a piece of the token.
    let issued: serde_json::Value = serde_json::from_slice(&out.stdout)
        .map_err(|_| anyhow::anyhow!("`t3 auth session issue` did not answer with JSON"))?;
    let session = issued["sessionId"]
        .as_str()
        .context("`t3` named no sessionId")?
        .to_string();
    let Some(token) = issued["token"].as_str().map(str::to_string) else {
        if let Err(e) = revoke(t3, &session, limit).await {
            eprintln!(
                "A T3 Code session was not ended ({e:#}): `t3 auth session revoke {session}`"
            );
        }
        anyhow::bail!("`t3` named no token");
    };
    Ok((session, token))
}

/// Ends the T3 Code session `id`, within `limit`.
pub(crate) async fn revoke(t3: &Path, id: &str, limit: std::time::Duration) -> Result<()> {
    let mut command = tokio::process::Command::new(t3);
    command
        .args(["auth", "session", "revoke", id])
        .stdin(std::process::Stdio::null())
        .kill_on_drop(true);
    let out = tokio::time::timeout(limit, command.output())
        .await
        .map_err(|_| anyhow::anyhow!("`t3 auth session revoke` did not end"))??;
    if !out.status.success() {
        anyhow::bail!("{}", String::from_utf8_lossy(&out.stderr).trim());
    }
    Ok(())
}

fn replace(data_dir: &Path, name: &str, value: &impl Serialize) -> Result<()> {
    let tmp = data_dir.join(format!(".{name}.tmp"));
    let file = data_dir.join(name);
    std::fs::write(&tmp, serde_json::to_vec(value)?)
        .and_then(|()| std::fs::rename(&tmp, &file))
        .with_context(|| format!("write {}", file.display()))
}

fn gone(path: &Path) -> Result<()> {
    match std::fs::remove_file(path) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
            Err(e).with_context(|| format!("remove {}", path.display()))
        }
        _ => Ok(()),
    }
}

pub(crate) fn write(data_dir: &Path, seat: &Seat) -> Result<()> {
    replace(data_dir, FILE, seat)
}

/// The end of a move that ends at home.
pub(crate) fn remove(data_dir: &Path) -> Result<()> {
    gone(&data_dir.join(CLAIM))?;
    gone(&data_dir.join(HOOKED))?;
    gone(&data_dir.join(LAUNCHED))?;
    gone(&data_dir.join(TOKEN))?;
    gone(&data_dir.join(SESSION))?;
    gone(&path(data_dir))
}

/// What the new chat says of itself, from its own shell. The host reads it and writes the seat.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Claim {
    pub attempt: String,
    pub thread: String,
}

/// The chat of this shell, when it is one and no terminal program's pane.
fn chat_shell(var: &impl Fn(&str) -> Option<String>) -> Result<String> {
    if PANE_MARKS
        .iter()
        .any(|k| var(k).is_some_and(|v| !v.is_empty()))
    {
        bail!(MARKED_CHAT);
    }
    var(THREAD_VAR)
        .filter(|v| !v.is_empty())
        .with_context(|| format!("this is no T3 Code chat: {THREAD_VAR} is not set"))
}

/// A hook ran in a chat while a move waits for one to claim the role: kept, as proof that the
/// folder's hooks reach that chat. Its first turn begins with one.
pub(crate) fn hooked(data_dir: &Path, var: impl Fn(&str) -> Option<String>) {
    let Ok(thread) = chat_shell(&var) else {
        return;
    };
    if let Read::Seat(Seat {
        attempt,
        at: At::Starting { .. },
        ..
    }) = read(data_dir)
        && let Err(e) = replace(data_dir, HOOKED, &Claim { attempt, thread })
    {
        eprintln!("agent-fleet: {e:#}");
    }
}

/// The host's note of the chat it launched for the attempt.
pub(crate) fn launched(data_dir: &Path, attempt: &str, thread: &str) -> Result<()> {
    let note = Claim {
        attempt: attempt.into(),
        thread: thread.into(),
    };
    replace(data_dir, LAUNCHED, &note)
}

/// The chat of a move under way that no claim has seated yet: known by the hook that ran in it,
/// else by the host's note of its launch. With the move's attempt.
pub(crate) fn starting(data_dir: &Path, session: &str) -> Option<(String, Place, String)> {
    let Read::Seat(Seat {
        attempt,
        at: At::Starting { place, .. },
        ..
    }) = read(data_dir)
    else {
        return None;
    };
    let thread = [HOOKED, LAUNCHED].iter().find_map(|file| {
        let note = std::fs::read(data_dir.join(file)).ok()?;
        let note: Claim = serde_json::from_slice(&note).ok()?;
        (note.attempt == attempt).then_some(note.thread)
    })?;
    (place.session == session).then_some((attempt, place, thread))
}

/// The chat gives up waiting to be seated. Under the lock the host seats under: either it is
/// seated by now, and the role is its own (`true`), or its claim is gone and nothing seats it.
pub(crate) fn withdraw(data_dir: &Path, var: impl Fn(&str) -> Option<String>) -> Result<bool> {
    let thread = chat_shell(&var)?;
    let _held = lock(data_dir)?;
    if let Read::Seat(Seat {
        at: At::Seated { thread: seated, .. },
        ..
    }) = read(data_dir)
        && seated == thread
    {
        return Ok(true);
    }
    gone(&data_dir.join(CLAIM))?;
    Ok(false)
}

/// Takes `word` for the chat this process runs in. Refused for a chat of an earlier move, and
/// for every shell that has a pane's mark.
pub(crate) fn claim(
    data_dir: &Path,
    word: &str,
    var: impl Fn(&str) -> Option<String>,
) -> Result<()> {
    let _held = lock(data_dir)?;
    let thread = chat_shell(&var)?;
    match read(data_dir) {
        Read::Seat(Seat {
            attempt,
            at: At::Starting { word: want, .. },
            ..
        }) if want == word => {
            let claim = Claim { attempt, thread };
            let hook = std::fs::read(data_dir.join(HOOKED)).unwrap_or_default();
            if serde_json::from_slice::<Claim>(&hook).ok().as_ref() != Some(&claim) {
                bail!("no hook of the fleet's ran in this chat: its folder does not reach it");
            }
            replace(data_dir, CLAIM, &claim)
        }
        _ => bail!("no move waits for this word"),
    }
}

/// The claim of the move `attempt`, if its chat made one.
pub(crate) fn claimed(data_dir: &Path, attempt: &str) -> Option<String> {
    let text = std::fs::read_to_string(data_dir.join(CLAIM)).ok()?;
    let claim: Claim = serde_json::from_str(&text).ok()?;
    (claim.attempt == attempt).then_some(claim.thread)
}

/// The coordinator's name, in the chat as in a pane.
pub(crate) const COORDINATOR: &str = "coordinator";

pub(crate) use crate::ended::PANE_MARKS;

static MARKED: OnceLock<()> = OnceLock::new();

/// What a shell that is nobody is told (`note_marked`).
pub(crate) const MARKED_SHELL: &str = "this shell is a T3 Code chat of the fleet and carries a \
    terminal pane's mark as well, so it is nobody here: start T3 Code from its own app icon, or \
    outside tmux and herdr";

/// Why a chat whose program carries a pane's mark is not taken in.
pub(crate) const MARKED_CHAT: &str = "T3 Code was started from a terminal pane and this chat \
    carries its mark: start T3 Code from its own app icon, or outside tmux and herdr";

/// Keeps that `main` found this process in a shell with both a chat's thread id and a pane's
/// mark: either may be the inherited one, so it speaks for neither.
pub(crate) fn note_marked() {
    let _ = MARKED.set(());
}

pub(crate) fn marked() -> bool {
    MARKED.get().is_some()
}

/// The T3 Code server a chat that can be the coordinator comes from.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Server {
    pub url: String,
    /// The process that listens there, and when it started: noted, so that one started anew
    /// shows.
    pub pid: u32,
    pub started: Option<chrono::DateTime<chrono::Utc>>,
}

/// Where the T3 Code app's server answers. A server started from a terminal pane hands that
/// pane's mark to every chat's shell (0.1.17), so the process that listens on the port is
/// read: a mark in its environment, or an environment that cannot be read, refuses.
pub(crate) fn server() -> Result<Server> {
    let file = crate::tmpdir::home()
        .context("no home directory")?
        .join(".t3/userdata/server-runtime.json");
    let text = std::fs::read_to_string(&file)
        .context("T3 Code is not running: open it, then run this again")?;
    server_of(&text, crate::platform::listener, crate::platform::environ)
}

/// Whether the app's server takes connections.
pub(crate) fn app_open() -> bool {
    let file = crate::tmpdir::home().map(|h| h.join(".t3/userdata/server-runtime.json"));
    let text = file.and_then(|f| std::fs::read_to_string(f).ok());
    let runtime = text.and_then(|t| serde_json::from_str::<serde_json::Value>(&t).ok());
    let port = runtime.and_then(|r| {
        let url = r["origin"].as_str()?;
        url.rsplit_once(':')?.1.trim_end_matches('/').parse().ok()
    });
    port.and_then(crate::platform::listener).is_some()
}

/// What `setup` and `setup --check` say of a coordinator in a chat.
pub(crate) fn in_chat(open: bool) -> String {
    match open {
        true => "the coordinator sits in a chat in T3 Code".into(),
        false => format!(
            "the coordinator sits in a chat in T3 Code, and {}",
            crate::state::AWAY
        ),
    }
}

fn server_of(
    runtime: &str,
    listener: impl Fn(u16) -> Option<u32>,
    environ: impl Fn(u32) -> Option<Vec<u8>>,
) -> Result<Server> {
    let runtime: serde_json::Value = serde_json::from_str(runtime)?;
    let url = runtime["origin"]
        .as_str()
        .context("T3 Code names no server address")?;
    let port = url
        .rsplit_once(':')
        .and_then(|(_, p)| p.trim_end_matches('/').parse().ok())
        .context("T3 Code's server address has no port")?;
    let pid = listener(port)
        .context("T3 Code is not running, or its server's process cannot be found")?;
    // No process has none: an empty answer is one the system held back.
    let env = environ(pid)
        .filter(|e| e.iter().any(|b| *b != 0))
        .context("cannot read how T3 Code's server was started: open the app anew")?;
    let marked = env.split(|b| *b == 0).any(|entry| {
        PANE_MARKS.iter().any(|mark| {
            entry
                .strip_prefix(mark.as_bytes())
                .is_some_and(|rest| rest.starts_with(b"=") && rest.len() > 1)
        })
    });
    if marked {
        bail!(MARKED_CHAT);
    }
    Ok(Server {
        url: url.into(),
        pid,
        started: crate::platform::started(pid),
    })
}

/// The id T3 Code gives every shell of a chat.
const THREAD_VAR: &str = "T3CODE_THREAD_ID";

static THREAD: OnceLock<String> = OnceLock::new();

/// Keeps the chat id this process was started with, and takes it out of the environment, so
/// that nothing the fleet starts inherits it: a herdr, tmux, hub, host or agent.
///
/// # Safety
/// No other thread of this process may run.
pub(crate) unsafe fn take_thread() {
    if let Ok(id) = std::env::var(THREAD_VAR) {
        let _ = THREAD.set(id);
    }
    // SAFETY: the caller's promise.
    unsafe { std::env::remove_var(THREAD_VAR) };
}

static CHAT: OnceLock<Place> = OnceLock::new();

/// Keeps that this process runs in the coordinator's chat, as `main` found at its start: a
/// hook asks who it runs for and has no data dir at hand.
pub(crate) fn note_chat(place: Place) {
    let _ = CHAT.set(place);
}

pub(crate) fn noted_chat() -> Option<&'static Place> {
    CHAT.get()
}

/// Gives `cmd` the chat id this process was started with. Only for a command run **for the
/// caller**, which is then the chat's own job; a daemon, a service, a multiplexer or an agent
/// gets none. A terminal program started in such a job still marks its panes, and the mark wins.
pub(crate) fn hand_on(cmd: &mut std::process::Command) {
    if let Some(id) = THREAD.get() {
        cmd.env(THREAD_VAR, id);
    }
}

/// `std::env::var`, with the chat's id as `take_thread` kept it.
pub(crate) fn var(key: &str) -> Option<String> {
    match THREAD.get() {
        Some(id) if key == THREAD_VAR => Some(id.clone()),
        _ => std::env::var(key).ok(),
    }
}

/// The session the coordinator serves, when `var` is the environment of its own chat's shell:
/// the chat the file seats, and no pane. It says who someone is as strongly as a pane's id
/// does, not more: a process of the same user can set either.
pub(crate) fn coordinator_chat(
    data_dir: &Path,
    var: impl Fn(&str) -> Option<String>,
) -> Option<Place> {
    if PANE_MARKS
        .iter()
        .any(|k| var(k).is_some_and(|v| !v.is_empty()))
    {
        return None;
    }
    let id = var(THREAD_VAR).filter(|v| !v.is_empty())?;
    match read(data_dir) {
        Read::Seat(Seat {
            at: At::Seated { place, thread },
            ..
        }) if thread == id => Some(place),
        _ => None,
    }
}

/// Whether the fleet may start a coordinator by itself (a restart after a crash, #2215). It takes
/// no session: a data dir is one fleet's, a fleet has one coordinator, and while that sits in a
/// chat none is to be started in any session.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum MayStart {
    Yes,
    /// It sits in a chat, or is on its way there or back.
    No,
    /// Nobody can know: start nothing, and say why.
    Unreadable(String),
    /// An earlier coordinator may still run: start nothing, and say why.
    Unproved(String),
}

/// Set on the host's own start of a coordinator on the way back: the move's attempt.
pub(crate) const ATTEMPT_ENV: &str = "AGENT_FLEET_MOVE_ATTEMPT";

/// Why `coordinator <program>` starts nothing now. On the way back only the host's own start
/// passes, which names the move's `attempt`: a second one by hand would run beside it.
pub(crate) fn refuse_start_by_command(data_dir: &Path, attempt: Option<&str>) -> Result<()> {
    match read(data_dir) {
        Read::Missing | Read::Seat(Seat { at: At::Home, .. }) => nothing_unproved(data_dir),
        Read::Seat(Seat {
            at: At::Returning { .. },
            attempt: now,
            ..
        }) if attempt == Some(now.as_str()) => nothing_unproved(data_dir),
        Read::Seat(Seat {
            at: At::Returning { .. },
            ..
        }) => bail!("the fleet is bringing the coordinator back and starts it itself"),
        Read::Seat(_) => bail!("{MOVED}: nothing was started. {WAY_BACK}"),
        Read::Unreadable(why) => bail!("{why}: nothing was started"),
    }
}

/// Refused while an earlier coordinator may still hold its conversation (#2409).
fn nothing_unproved(data_dir: &Path) -> Result<()> {
    match crate::ended::unproved::refusal(data_dir) {
        Some(why) => bail!("{why}: nothing was started"),
        None => Ok(()),
    }
}

/// What is said of a coordinator that is not in a pane.
pub(crate) const MOVED: &str = "the coordinator sits in a chat in T3 Code, or is on its way there";
pub(crate) const WAY_BACK: &str = "`agent-fleet coordinator move --to herdr` brings it back";

pub(crate) fn may_start_coordinator(data_dir: &Path) -> MayStart {
    match read(data_dir) {
        Read::Missing | Read::Seat(Seat { at: At::Home, .. }) => {
            crate::ended::unproved::refusal(data_dir).map_or(MayStart::Yes, MayStart::Unproved)
        }
        Read::Seat(_) => MayStart::No,
        Read::Unreadable(why) => MayStart::Unreadable(why),
    }
}

#[cfg(test)]
mod unproved_tests {
    use super::*;

    /// Both gates every start goes through (#2409). A program that keeps no records cannot be
    /// asked, so its end stays not known.
    #[test]
    fn both_gates_refuse_while_an_earlier_coordinator_is_not_proved_ended() {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path();
        assert!(refuse_start_by_command(data, None).is_ok());
        let held = crate::ended::Held {
            kind: "nothing".into(),
            pid: 1,
            started: chrono::Utc::now(),
            session: "s".into(),
            folder: data.into(),
            folder_set: None,
            program: data.join("x"),
            sees_shells: true,
            marks: Default::default(),
        };
        crate::ended::unproved::add(data, &held).unwrap();
        let why = format!("{:#}", refuse_start_by_command(data, None).unwrap_err());
        assert!(why.ends_with("nothing was started"), "{why}");
        assert!(matches!(may_start_coordinator(data), MayStart::Unproved(_)));
        crate::ended::unproved::forget(data).unwrap();
        assert_eq!(may_start_coordinator(data), MayStart::Yes);
    }

    /// A note the host's look took refuses nothing where its records cannot be read, as after an
    /// update of the program; one a rotation or a move left does, and a look never undoes that.
    #[test]
    fn a_note_only_seen_at_work_refuses_nothing_where_it_cannot_be_told() {
        use crate::ended::unproved;
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path();
        // This process, so the note's one is still there.
        let pid = std::process::id();
        let held = crate::ended::Held {
            kind: "nothing".into(),
            pid,
            started: crate::platform::started_exact(pid).unwrap(),
            session: "s".into(),
            folder: data.into(),
            folder_set: None,
            program: data.join("x"),
            sees_shells: true,
            marks: Default::default(),
        };
        let later = || std::time::Instant::now() + std::time::Duration::from_secs(60);
        unproved::seen(data, Some(&held), later()).unwrap();
        assert!(refuse_start_by_command(data, None).is_ok());
        assert_eq!(may_start_coordinator(data), MayStart::Yes);
        assert!(unproved::unread(data).is_some());

        unproved::add(data, &held).unwrap();
        unproved::seen(data, Some(&held), later()).unwrap();

        assert!(refuse_start_by_command(data, None).is_err());
        assert!(matches!(may_start_coordinator(data), MayStart::Unproved(_)));
        assert_eq!(unproved::unread(data), None);
    }
}

#[cfg(test)]
mod claim_tests {
    use super::*;

    #[test]
    fn a_coordinator_is_started_by_command_only_where_none_sits_elsewhere() {
        let dir = tempfile::tempdir().unwrap();
        let by_hand = || refuse_start_by_command(dir.path(), None);
        let as_host = |a| refuse_start_by_command(dir.path(), Some(a));
        assert!(by_hand().is_ok());
        let place = Place {
            session: "s".into(),
            program: "claude".into(),
            url: "u".into(),
            token_file: "t".into(),
        };
        let at = |at| {
            let seat = Seat {
                version: 1,
                attempt: "one".into(),
                at,
            };
            write(dir.path(), &seat).unwrap();
        };
        at(At::Agreed(place.clone()));
        assert!(by_hand().is_err());
        at(At::Seated {
            place: place.clone(),
            thread: "th".into(),
        });
        assert!(by_hand().is_err());
        at(At::Returning {
            place,
            thread: None,
        });
        assert!(by_hand().is_err(), "it would run beside the host's own");
        assert!(as_host("older").is_err());
        assert!(as_host("one").is_ok());
        std::fs::write(path(dir.path()), "{").unwrap();
        assert!(by_hand().is_err());
    }

    #[test]
    fn a_server_started_in_a_pane_or_unreadable_is_refused() {
        let runtime = r#"{"origin": "http://127.0.0.1:41"}"#;
        let with = |env: &'static [u8]| {
            server_of(
                runtime,
                |port| (port == 41).then_some(7),
                move |_| Some(env.to_vec()),
            )
        };
        assert_eq!(with(b"HOME=/x\0TMUX_PANE=\0").unwrap().pid, 7);
        for marked in [
            &b"HOME=/x\0HERDR_PANE_ID=w:1\0"[..],
            b"TMUX_PANE=%1",
            b"ORCA_PANE_KEY=k",
        ] {
            let said = server_of(runtime, |_| Some(7), |_| Some(marked.to_vec())).unwrap_err();
            assert_eq!(said.to_string(), MARKED_CHAT);
        }
        assert!(server_of(runtime, |_| Some(7), |_| None).is_err());
        assert!(server_of(runtime, |_| None, |_| Some(b"A=b".to_vec())).is_err());
        for empty in [&b""[..], b"\0\0"] {
            assert!(server_of(runtime, |_| Some(7), |_| Some(empty.to_vec())).is_err());
        }
        // Started anew meanwhile, from a pane: the next look reads the new process.
        let env = |pid| {
            Some(match pid {
                7 => b"A=b".to_vec(),
                _ => b"TMUX_PANE=%1".to_vec(),
            })
        };
        assert!(server_of(runtime, |_| Some(7), env).is_ok());
        assert!(server_of(runtime, |_| Some(8), env).is_err());
    }

    #[test]
    fn a_word_is_claimed_once_by_a_chat_of_this_move_only() {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path();
        let place = Place {
            session: "s".into(),
            program: "claude".into(),
            url: "u".into(),
            token_file: "t".into(),
        };
        let chat = |k: &str| (k == THREAD_VAR).then(|| "th".to_string());
        assert!(claim(data, "w", chat).is_err(), "no file");
        let agreed = Seat::begin(place.clone());
        let old = agreed
            .advance(&agreed.attempt, At::OldEnded(place.clone()))
            .unwrap();
        let starting = old
            .advance(
                &old.attempt,
                At::Starting {
                    place: place.clone(),
                    word: "w".into(),
                },
            )
            .unwrap();
        write(data, &starting).unwrap();
        assert!(claim(data, "old-word", chat).is_err());
        let in_pane = |k: &str| (k == THREAD_VAR || k == "TMUX_PANE").then(|| "th".to_string());
        assert!(claim(data, "w", in_pane).is_err());
        assert!(claim(data, "w", |_| None).is_err());
        assert_eq!(claimed(data, &starting.attempt), None);
        let unhooked = claim(data, "w", chat).unwrap_err();
        assert!(unhooked.to_string().contains("no hook"), "{unhooked}");
        hooked(data, |k| (k == THREAD_VAR).then(|| "another".to_string()));
        assert!(claim(data, "w", chat).is_err());
        hooked(data, chat);
        claim(data, "w", chat).unwrap();
        assert!(!withdraw(data, chat).unwrap(), "not seated yet: taken back");
        assert_eq!(claimed(data, &starting.attempt), None);
        claim(data, "w", chat).unwrap();
        assert_eq!(claimed(data, &starting.attempt).as_deref(), Some("th"));
        assert_eq!(claimed(data, "another"), None);
        // Returned meanwhile: a chat that comes late is refused.
        let returning = starting
            .advance(
                &starting.attempt,
                At::Returning {
                    place,
                    thread: None,
                },
            )
            .unwrap();
        write(data, &returning).unwrap();
        assert!(claim(data, "w", chat).is_err());
        remove(data).unwrap();
        assert_eq!(read(data), Read::Missing);
        assert_eq!(claimed(data, &starting.attempt), None);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn place() -> Place {
        Place {
            session: "s".into(),
            program: "p".into(),
            url: "http://127.0.0.1:1".into(),
            token_file: "/t".into(),
        }
    }

    fn all() -> Vec<At> {
        let place = place();
        vec![
            At::Home,
            At::Agreed(place.clone()),
            At::OldEnded(place.clone()),
            At::Starting {
                place: place.clone(),
                word: "w".into(),
            },
            At::Seated {
                place: place.clone(),
                thread: "t".into(),
            },
            At::Returning {
                place,
                thread: None,
            },
        ]
    }

    fn write(dir: &Path, text: &str) {
        std::fs::write(path(dir), text).unwrap();
    }

    #[test]
    fn only_the_tables_moves_are_made_and_an_older_attempt_makes_none() {
        let listed: Vec<(usize, usize)> = (0..6)
            .flat_map(|a| (0..6).map(move |b| (a, b)))
            .filter(|&(a, b)| all()[a].can_become(&all()[b]))
            .collect();
        let table = [
            (0, 1),
            (1, 0),
            (1, 2),
            (2, 0),
            (2, 3),
            (2, 5),
            (3, 4),
            (3, 5),
            (4, 5),
            (5, 0),
        ];
        assert_eq!(listed, table);
        let first = Seat::begin(place());
        let id = first.attempt.clone();
        let ended = first.advance(&id, all()[2].clone()).unwrap();
        assert_eq!(ended.attempt, id);
        assert!(first.advance(&id, all()[4].clone()).is_err(), "not listed");
        // A later move, after the file was removed, has another id.
        let next = Seat::begin(place());
        assert!(next.advance(&id, all()[2].clone()).is_err(), "older");
        let home = Seat {
            at: At::Home,
            ..next
        };
        let id = home.attempt.clone();
        assert!(home.advance(&id, all()[1].clone()).is_err(), "only begin");
    }

    #[test]
    fn every_state_reads_back_and_only_no_file_or_home_lets_the_fleet_start_one() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(read(dir.path()), Read::Missing);
        assert_eq!(may_start_coordinator(dir.path()), MayStart::Yes);
        for (n, at) in all().into_iter().enumerate() {
            let seat = Seat {
                version: 1,
                attempt: "a".into(),
                at,
            };
            write(dir.path(), &serde_json::to_string(&seat).unwrap());
            assert_eq!(read(dir.path()), Read::Seat(seat));
            let want = if n == 0 { MayStart::Yes } else { MayStart::No };
            assert_eq!(may_start_coordinator(dir.path()), want);
        }
    }

    #[test]
    fn a_broken_or_newer_file_is_not_no_file() {
        let dir = tempfile::tempdir().unwrap();
        for text in [
            "",
            "{",
            r#"{"version":1,"attempt":"a","state":"gone"}"#,
            r#"{"version":1,"attempt":"a","state":"seated","thread":"t"}"#,
            r#"{"version":2,"attempt":"a","state":"home"}"#,
        ] {
            write(dir.path(), text);
            assert!(
                matches!(read(dir.path()), Read::Unreadable(_)),
                "{text:?}: {:?}",
                read(dir.path())
            );
            assert!(matches!(
                may_start_coordinator(dir.path()),
                MayStart::Unreadable(_)
            ));
        }
    }

    /// A field a later build of the same version adds does not make the file unreadable.
    #[test]
    fn an_unknown_field_is_passed_over() {
        let dir = tempfile::tempdir().unwrap();
        write(
            dir.path(),
            r#"{"version":1,"attempt":"a","state":"home","later":true}"#,
        );
        assert_eq!(may_start_coordinator(dir.path()), MayStart::Yes);
    }

    #[test]
    fn a_chats_shell_is_the_coordinator_only_while_it_is_seated_and_in_no_pane() {
        let dir = tempfile::tempdir().unwrap();
        let env = |pairs: &'static [(&'static str, &'static str)]| {
            move |key: &str| {
                pairs
                    .iter()
                    .find(|(k, _)| *k == key)
                    .map(|(_, v)| v.to_string())
            }
        };
        let chat = env(&[("T3CODE_THREAD_ID", "mcp:chat")]);
        let said = |var| coordinator_chat(dir.path(), var);
        assert_eq!(said(chat), None, "no file");

        let write = |state: &str, thread: &str| {
            let seat = serde_json::json!({"version": 1, "attempt": "a", "state": state,
                "session": "s", "program": "claude", "url": "http://127.0.0.1:1",
                "token_file": "/none", "thread": thread});
            std::fs::write(path(dir.path()), seat.to_string()).unwrap();
        };
        write("seated", "mcp:chat");
        assert_eq!(said(chat).unwrap().session, "s");
        for other in [
            env(&[("T3CODE_THREAD_ID", "mcp:of-a-person")]),
            env(&[]),
            // herdr, tmux or Orca started from the chat hands its id on.
            env(&[("T3CODE_THREAD_ID", "mcp:chat"), ("HERDR_PANE_ID", "w:1")]),
            env(&[("T3CODE_THREAD_ID", "mcp:chat"), ("TMUX_PANE", "%1")]),
            env(&[("T3CODE_THREAD_ID", "mcp:chat"), ("ORCA_PANE_KEY", "k")]),
        ] {
            assert_eq!(said(other), None);
        }
        // Being moved back: the coordinator that takes over is the only one.
        write("returning", "mcp:chat");
        assert_eq!(said(chat), None);
    }
}
