//! One agent's pane as the board's Panes tab shows and types into it (#1397, #1500): find it,
//! check its occupant, read its size, stream its output, type, read its history, hold it at a
//! size. herdr's half is `herdr/view.rs`, tmux's `tmux/view.rs`, Orca's `orca/view.rs`.

use std::io::ErrorKind;
use std::path::Path;
use std::process::Stdio;
use std::time::{Duration, Instant};

use tokio::io::{AsyncBufReadExt, BufReader, Lines};
use tokio::process::{ChildStdin, ChildStdout, Command};

use super::herdr::view as herdr;
use super::herdr::{NotReached, WriteBroke};
use super::orca::view as orca;
use super::tmux::view as tmux;
use super::{NotTaken, mux_gone};
pub(crate) use herdr::sessions;
pub(crate) use orca::panes as orca_panes;

/// The lines of history one request reads.
const HISTORY: u32 = 2000;

/// Leaves what it starts to init at once: the hub execs its own replacement on every update, and
/// a child it had not reaped by then would stay a zombie. What ends the child is the pipe on
/// stdin, closed when the hub drops it, dies or execs.
pub(super) const DETACHED: &str = r#"exec 3<&0
"$@" <&3 3<&- &"#;

/// `DETACHED` for a child that does not leave on a closed stdin: a shell waits on it and ends
/// the child.
pub(super) const KILLED: &str = r#"exec 3<&0
( "$@" <&3 3<&- & child=$!; exec >/dev/null; cat <&3 >/dev/null; kill $child 2>/dev/null ) &"#;

/// A detached process of one socket: the pipe whose closing ends it, and what it prints.
pub(super) struct Held {
    pub(super) stdin: ChildStdin,
    pub(super) stdout: BufReader<ChildStdout>,
}

impl Held {
    /// `sh`, a `Command` for a shell, running `args` under `wrapper`.
    pub(super) async fn start(mut sh: Command, wrapper: &str, args: &[&str]) -> Option<Held> {
        sh.args(["-c", wrapper])
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        let mut child = sh.spawn().ok()?;
        // Taken first: `wait` closes a stdin still in the child.
        let (stdin, stdout) = (child.stdin.take()?, child.stdout.take()?);
        // The shell exits at once, and is reaped here.
        child.wait().await.ok()?;
        Some(Held {
            stdin,
            stdout: BufReader::new(stdout),
        })
    }
}

/// A held size: what it says is read, its end is the end of the hold.
pub(crate) struct Fit {
    _stdin: ChildStdin,
    lines: Lines<BufReader<ChildStdout>>,
}

impl Fit {
    pub(super) fn of(held: Held) -> Fit {
        Fit {
            _stdin: held.stdin,
            lines: held.stdout.lines(),
        }
    }

    /// A `terminal.closed` line with its reason, or `None` when the holder ended. Cancel safe.
    pub(crate) async fn next_line(&mut self) -> Option<String> {
        self.lines.next_line().await.ok().flatten()
    }
}

/// What a failed call to a pane proves (#2879).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Proof {
    /// It was refused: a check says no, a write did not happen, and asking again says the same.
    Refused,
    /// Nothing of a write was sent: it may be tried again.
    Unsent,
    /// A write may have happened, so it is tried again only where the multiplexer types a call
    /// once (`View::new_call`); a check says nothing.
    Unsure,
    /// It was typed too long ago to be written now.
    Late,
}

/// How a call to a pane failed, for the log (#2879): a kind and the system's own, and never a
/// message, which could give back what was typed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Broke {
    NothingSent(ErrorKind),
    Writing(Option<ErrorKind>),
    NoAnswer,
    /// The connection, or the multiplexer's own program, ended first.
    Ended(Option<ErrorKind>),
    Refused,
}

impl Broke {
    pub(crate) fn of(e: &anyhow::Error) -> Broke {
        let io = (e.chain())
            .find_map(|c| c.downcast_ref::<std::io::Error>())
            .map(std::io::Error::kind);
        if let Some(NotReached(kind)) = e.downcast_ref() {
            Broke::NothingSent(*kind)
        } else if e.is::<NotTaken>() {
            Broke::Refused
        } else if e.is::<WriteBroke>() {
            Broke::Writing(io)
        } else if e.is::<tokio::time::error::Elapsed>() {
            Broke::NoAnswer
        } else {
            Broke::Ended(io)
        }
    }
}

impl std::fmt::Display for Broke {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let (what, io) = match self {
            Broke::NothingSent(io) => ("nothing was sent", Some(io)),
            Broke::Writing(io) => ("broke while it was sent", io.as_ref()),
            Broke::NoAnswer => ("no answer in time", None),
            Broke::Ended(io) => ("ended before its answer", io.as_ref()),
            Broke::Refused => ("refused", None),
        };
        f.write_str(what)?;
        io.map_or(Ok(()), |io| write!(f, " ({io})"))
    }
}

/// A failed call to a pane: what is certain, and the words for the page.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Fault {
    pub(crate) proof: Proof,
    pub(crate) why: String,
    /// For the log; `None` when no call failed: a plain no.
    pub(crate) broke: Option<Broke>,
}

impl Fault {
    pub(crate) fn new(proof: Proof, why: impl Into<String>) -> Fault {
        Fault {
            proof,
            why: why.into(),
            broke: None,
        }
    }

    pub(crate) fn broke(self, broke: Broke) -> Fault {
        Fault {
            broke: Some(broke),
            ..self
        }
    }

    /// Of a write that went out and had no answer in its time.
    pub(crate) fn unanswered() -> Fault {
        let why = "it was not confirmed in time: look before you type it again";
        Fault::new(Proof::Unsure, why).broke(Broke::NoAnswer)
    }

    /// Of a check by `who`: `no` when it said that the pane or its agent is not there.
    pub(super) fn of_check(e: &anyhow::Error, who: &str, no: &str) -> Fault {
        let gone = ["pane_not_found", "agent_not_found", "session_not_found"];
        match mux_gone(e, &gone) {
            true => Fault::new(Proof::Refused, no),
            false => Fault::new(Proof::Unsure, format!("{who} did not answer")).broke(Broke::of(e)),
        }
    }

    /// Of a write through `who`.
    pub(super) fn of_write(e: &anyhow::Error, who: &str) -> Fault {
        let fault = if e.is::<NotReached>() {
            Fault::new(Proof::Unsent, format!("{who} could not be reached"))
        } else if e.is::<NotTaken>() {
            Fault::new(Proof::Refused, format!("{who} did not take the input"))
        } else {
            let why = format!("{who} did not confirm it: look before you type it again");
            Fault::new(Proof::Unsure, why)
        };
        fault.broke(Broke::of(e))
    }
}

/// Words alone are a refusal.
impl From<String> for Fault {
    fn from(why: String) -> Fault {
        Fault::new(Proof::Refused, why)
    }
}

impl From<&str> for Fault {
    fn from(why: &str) -> Fault {
        why.to_string().into()
    }
}

impl From<Fault> for String {
    fn from(fault: Fault) -> String {
        fault.why
    }
}

/// How long a multiplexer may leave one question unanswered, before something is typed: slower ones
/// are waited for (#2879).
pub(crate) const SILENT: Duration = Duration::from_millis(if cfg!(test) { 1_000 } else { 4_000 });

/// How long the checks of an open view may fail before it ends: longer than a write of a
/// page with no name is tried, so what was not typed is still named on the view it was typed into.
/// A page with a name hears of it on its next view too. A check that hangs fails only when its call
/// ends.
const FAILING: Duration = Duration::from_millis(if cfg!(test) { 2_500 } else { 5_000 });

/// How soon a failed check is made again: sooner than the next one's turn, so that short failures
/// that keep time with the turns do not look like one long failure.
pub(crate) const AGAIN: Duration = Duration::from_millis(if cfg!(test) { 20 } else { 200 });

/// The checks of an open view (#2879): one that says the pane is gone ends it at once, others only
/// when none was good for `FAILING`.
#[derive(Default)]
pub(crate) struct Checks {
    /// When the first check since the last good one was asked for.
    failing: Option<Instant>,
    said: bool,
}

impl Checks {
    /// What the check asked for at `asked` said: its answer, `None` for a failure that is waited
    /// out, or why the view ends.
    pub(crate) fn heard<T>(
        &mut self,
        asked: Instant,
        got: Result<T, Fault>,
    ) -> Result<Option<T>, String> {
        let fault = match got {
            Ok(good) => {
                self.failing = None;
                return Ok(Some(good));
            }
            Err(fault) => fault,
        };
        let since = *self.failing.get_or_insert(asked);
        if fault.proof == Proof::Refused || since.elapsed() >= FAILING {
            return Err(fault.why);
        }
        Ok(None)
    }

    /// What to tell the page when it changed: whether the view may be old. `asked`: when the check
    /// still under way was asked for.
    pub(crate) fn word(&mut self, asked: Option<Instant>) -> Option<String> {
        let old = self.failing.is_some() || asked.is_some_and(|at| at.elapsed() >= FAILING);
        (old != std::mem::replace(&mut self.said, old))
            .then(|| serde_json::json!({ "type": "stale", "on": old }).to_string())
    }
}

/// The end of the check under way and when it was asked for; never, when there is none. Cancel
/// safe: the check stays where it is.
pub(crate) async fn answered<T>(
    asking: &mut Option<(Instant, impl Future<Output = T> + Unpin)>,
) -> (Instant, T) {
    match asking {
        Some((asked, check)) => (*asked, check.await),
        None => std::future::pending().await,
    }
}

/// What a stream says next.
pub(crate) enum Output {
    /// A `terminal.frame` message for the page.
    Frame(String),
    /// The pane or the stream is over, and why.
    Gone(String),
}

/// One agent's pane.
#[derive(Clone)]
pub(crate) enum View {
    Herdr(herdr::View),
    Tmux(tmux::View),
    Orca(orca::View),
}

/// The pane's output at one size; a new size takes a new one.
pub(crate) enum Stream {
    Herdr(herdr::Stream),
    Tmux(tmux::Stream),
    Orca(orca::Stream),
}

impl Stream {
    /// Cancel safe.
    pub(crate) async fn next(&mut self) -> Output {
        match self {
            Stream::Herdr(s) => s.next().await,
            Stream::Tmux(s) => s.next().await,
            Stream::Orca(s) => s.next().await,
        }
    }
}

impl View {
    /// `pane` of the herdr session `session`, at its socket; `bin` is the herdr binary.
    pub(crate) fn herdr(bin: &str, sock: &Path, session: &str, pane: &str) -> View {
        View::Herdr(herdr::View::new(bin, sock, session, pane))
    }

    /// `pane` on the tmux server of the fleet `instance`, when it carries the fleet's mark and
    /// the name `name`.
    pub(crate) async fn tmux(
        instance: &str,
        session: &str,
        pane: &str,
        name: &str,
    ) -> Result<View, String> {
        tmux::View::find(instance, session, pane, name)
            .await
            .map(View::Tmux)
    }

    /// The terminal `handle` among Orca's `panes`, titled with the agent's `name`.
    pub(crate) fn orca(
        bin: &str,
        panes: &super::Panes,
        handle: &str,
        name: &str,
    ) -> Result<View, String> {
        orca::View::find(bin, panes, handle, name).map(View::Orca)
    }

    /// Whether `other` is this very terminal, as both were last seen: what is remembered of one is
    /// not said of another under the same name (#2879).
    pub(crate) fn is_same(&self, other: &View) -> bool {
        match (self, other) {
            (View::Herdr(a), View::Herdr(b)) => a.is_same(b),
            (View::Tmux(a), View::Tmux(b)) => a.is_same(b),
            (View::Orca(a), View::Orca(b)) => a.is_same(b),
            _ => false,
        }
    }

    /// Whether the multiplexer only reads this pane's screen: no history, and no held size.
    pub(crate) fn only_reads(&self) -> bool {
        matches!(self, View::Orca(_))
    }

    /// Refused unless the pane still holds the agent `name`: text must never reach a shell or a
    /// new occupant. Asked before every write.
    pub(crate) async fn occupied(&self, name: Option<&str>) -> Result<bool, Fault> {
        match self {
            View::Herdr(v) => v.occupied(name).await,
            View::Tmux(v) => v.occupied().await.map(|()| false),
            View::Orca(v) => v.occupied().await.map(|()| false),
        }
    }

    /// The pane's columns and rows; an error once it is closed. `tty` reads a shell's terminal.
    pub(crate) async fn size(
        &self,
        tty: fn(u32) -> Option<(u16, u16)>,
    ) -> Result<(u16, u16), Fault> {
        match self {
            View::Herdr(v) => v.size(tty).await,
            View::Tmux(v) => v.size().await,
            // Orca names no size: each frame carries the one it drew.
            View::Orca(_) => Ok(orca::SIZE),
        }
    }

    pub(crate) async fn stream(&self, size: (u16, u16)) -> Option<Stream> {
        match self {
            View::Herdr(v) => v.stream(size).await.map(Stream::Herdr),
            View::Tmux(v) => v.stream().await.map(Stream::Tmux),
            View::Orca(v) => v.stream().await.map(Stream::Orca),
        }
    }

    /// Whether the person at the pane's machine has it scrolled back, as of the last `size`. Only
    /// herdr says; its writes bring the pane to its end first.
    pub(crate) fn scrolled_back(&self) -> bool {
        matches!(self, View::Herdr(v) if v.scrolled_back())
    }

    /// What to tell the page of it, when it is not what `said` holds: a viewer hears of it too,
    /// though only a write scrolls.
    pub(crate) fn back_word(&self, said: &mut bool) -> Option<String> {
        let back = self.scrolled_back();
        (back != std::mem::replace(said, back))
            .then(|| serde_json::json!({ "type": "scrolled", "back": back }).to_string())
    }

    /// What is typed from here on is another call, not the last one tried again. Whether the
    /// multiplexer types a call only once, however often it is tried (#2879).
    pub(crate) fn new_call(&self) -> bool {
        matches!(self, View::Tmux(v) if v.new_call())
    }

    /// Whether the pane's screen shows a question: what was typed before it came up would pick an
    /// answer (#2879).
    pub(crate) async fn asks(&self) -> anyhow::Result<bool> {
        let screen = match self {
            View::Herdr(v) => v.screen().await?,
            View::Tmux(v) => v.screen().await?,
            View::Orca(v) => v.screen().await?,
        };
        Ok(crate::program::screen::dialog_open(screen.trim_end()))
    }

    /// Bytes as typed. The caller has just asked `occupied`, as for `paste` and `key`.
    pub(crate) async fn text(&self, text: &str) -> Result<(), Fault> {
        match self {
            View::Herdr(v) => v.text(text).await,
            View::Tmux(v) => v.text(text).await,
            View::Orca(v) => v.text(text).await,
        }
    }

    /// Bracketed when the program in the pane asked for bracketed paste.
    pub(crate) async fn paste(&self, text: &str) -> Result<(), Fault> {
        match self {
            View::Herdr(v) => v.paste(text).await,
            View::Tmux(v) => v.paste(text).await,
            View::Orca(v) => v.paste(text).await,
        }
    }

    /// `up`, `down`, `left` or `right`, encoded for the pane's cursor-key mode.
    pub(crate) async fn key(&self, key: &str) -> Result<(), Fault> {
        match self {
            View::Herdr(v) => v.key(key).await,
            View::Tmux(v) => v.key(key).await,
            View::Orca(v) => v.key(key).await,
        }
    }

    /// The last `lines` of output, all that a request reads when none are named, and whether the
    /// multiplexer keeps nothing of the program above its screen.
    pub(crate) async fn history(&self, lines: Option<u32>) -> Result<(String, bool), String> {
        let lines = lines.unwrap_or(HISTORY).clamp(1, HISTORY);
        match self {
            View::Herdr(v) => v.history(lines).await,
            View::Tmux(v) => v.history(lines).await,
            View::Orca(_) => Err("Orca gives no readable history".into()),
        }
    }

    /// Holds the pane at this size until the `Fit` is dropped.
    pub(crate) async fn fit(&self, size: (u16, u16)) -> Option<Fit> {
        match self {
            View::Herdr(v) => v.fit(size).await,
            View::Tmux(v) => v.fit(size).await,
            View::Orca(_) => None,
        }
    }
}

pub(crate) fn base64(bytes: &[u8]) -> String {
    const ABC: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let n = (0..3).fold(0u32, |n, i| {
            n << 8 | u32::from(chunk.get(i).copied().unwrap_or(0))
        });
        for i in 0..4 {
            out.push(if i <= chunk.len() {
                char::from(ABC[(n >> (18 - 6 * i) & 63) as usize])
            } else {
                '='
            });
        }
    }
    out
}
