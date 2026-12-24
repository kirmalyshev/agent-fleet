//! One agent's pane as the board's Panes tab shows and types into it (#1397, #1500): find it,
//! check its occupant, read its size, stream its output, type, read its history, hold it at a
//! size. herdr's half is `herdr/view.rs`, tmux's `tmux/view.rs`; Orca has none yet.

use std::path::Path;
use std::process::Stdio;

use tokio::io::{AsyncBufReadExt, BufReader, Lines};
use tokio::process::{ChildStdin, ChildStdout, Command};

use super::herdr::view as herdr;
use super::tmux::view as tmux;
pub(crate) use herdr::sessions;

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
}

/// The pane's output at one size; a new size takes a new one.
pub(crate) enum Stream {
    Herdr(herdr::Stream),
    Tmux(tmux::Stream),
}

impl Stream {
    /// Cancel safe.
    pub(crate) async fn next(&mut self) -> Output {
        match self {
            Stream::Herdr(s) => s.next().await,
            Stream::Tmux(s) => s.next().await,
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

    /// Refused unless the pane still holds the agent `name`: text must never reach a shell or a
    /// new occupant. Asked before every write.
    pub(crate) async fn occupied(&self, name: Option<&str>) -> Result<(), String> {
        match self {
            View::Herdr(v) => v.occupied(name).await,
            View::Tmux(v) => v.occupied().await,
        }
    }

    /// The pane's columns and rows; an error once it is closed. `tty` reads a shell's terminal.
    pub(crate) async fn size(
        &self,
        tty: fn(u32) -> Option<(u16, u16)>,
    ) -> Result<(u16, u16), String> {
        match self {
            View::Herdr(v) => v.size(tty).await,
            View::Tmux(v) => v.size().await,
        }
    }

    pub(crate) async fn stream(&self, size: (u16, u16)) -> Option<Stream> {
        match self {
            View::Herdr(v) => v.stream(size).await.map(Stream::Herdr),
            View::Tmux(v) => v.stream().await.map(Stream::Tmux),
        }
    }

    /// Bytes as typed. The caller has just asked `occupied`, as for `paste` and `key`.
    pub(crate) async fn text(&self, text: &str) -> Result<(), String> {
        match self {
            View::Herdr(v) => v.text(text).await,
            View::Tmux(v) => v.text(text).await,
        }
    }

    /// Bracketed when the program in the pane asked for bracketed paste.
    pub(crate) async fn paste(&self, text: &str) -> Result<(), String> {
        match self {
            View::Herdr(v) => v.paste(text).await,
            View::Tmux(v) => v.paste(text).await,
        }
    }

    /// `up`, `down`, `left` or `right`, encoded for the pane's cursor-key mode.
    pub(crate) async fn key(&self, key: &str) -> Result<(), String> {
        match self {
            View::Herdr(v) => v.key(key).await,
            View::Tmux(v) => v.key(key).await,
        }
    }

    pub(crate) async fn history(&self) -> Result<String, String> {
        match self {
            View::Herdr(v) => v.history(HISTORY).await,
            View::Tmux(v) => v.history(HISTORY).await,
        }
    }

    /// Holds the pane at this size until the `Fit` is dropped.
    pub(crate) async fn fit(&self, size: (u16, u16)) -> Option<Fit> {
        match self {
            View::Herdr(v) => v.fit(size).await,
            View::Tmux(v) => v.fit(size).await,
        }
    }
}
