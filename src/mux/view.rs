//! One agent's pane as the board's Panes tab shows and types into it (#1397, #1500): find it,
//! check its occupant, read its size, stream its output, type, read its history, hold it at a
//! size. herdr's half is `herdr/view.rs`, tmux's `tmux/view.rs`, Orca's `orca/view.rs`, Herdr
//! App's, which only reads, `herdr_app/view.rs`.

use std::path::Path;
use std::process::Stdio;

use tokio::io::{AsyncBufReadExt, BufReader, Lines};
use tokio::process::{ChildStdin, ChildStdout, Command};

use super::herdr::view as herdr;
use super::herdr_app::view as herdr_app;
use super::orca::view as orca;
use super::tmux::view as tmux;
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
    HerdrApp(herdr_app::View),
}

/// The pane's output at one size; a new size takes a new one.
pub(crate) enum Stream {
    Herdr(herdr::Stream),
    Tmux(tmux::Stream),
    Orca(orca::Stream),
    HerdrApp(herdr_app::Stream),
}

impl Stream {
    /// Cancel safe.
    pub(crate) async fn next(&mut self) -> Output {
        match self {
            Stream::Herdr(s) => s.next().await,
            Stream::Tmux(s) => s.next().await,
            Stream::Orca(s) => s.next().await,
            Stream::HerdrApp(s) => s.next().await,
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

    /// The terminal `address` of Herdr App's Core at `socket`, when it is `instance`'s and
    /// carries the name `name`.
    pub(crate) async fn herdr_app(
        socket: &Path,
        instance: &str,
        address: &str,
        name: &str,
    ) -> Result<View, String> {
        herdr_app::View::find(socket, instance, address, name)
            .await
            .map(View::HerdrApp)
    }

    /// Whether the multiplexer only reads this pane's screen: no history, and no held size.
    pub(crate) fn only_reads(&self) -> bool {
        matches!(self, View::Orca(_) | View::HerdrApp(_))
    }

    /// Whether anything can be typed into this pane from here.
    pub(crate) fn takes_typing(&self) -> bool {
        !matches!(self, View::HerdrApp(_))
    }

    /// Refused unless the pane still holds the agent `name`: text must never reach a shell or a
    /// new occupant. Asked before every write.
    pub(crate) async fn occupied(&self, name: Option<&str>) -> Result<(), String> {
        match self {
            View::Herdr(v) => v.occupied(name).await,
            View::Tmux(v) => v.occupied().await,
            View::Orca(v) => v.occupied().await,
            View::HerdrApp(v) => v.occupied().await,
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
            // Orca names no size: each frame carries the one it drew.
            View::Orca(_) => Ok(orca::SIZE),
            View::HerdrApp(v) => v.size().await,
        }
    }

    pub(crate) async fn stream(&self, size: (u16, u16)) -> Option<Stream> {
        match self {
            View::Herdr(v) => v.stream(size).await.map(Stream::Herdr),
            View::Tmux(v) => v.stream().await.map(Stream::Tmux),
            View::Orca(v) => v.stream().await.map(Stream::Orca),
            View::HerdrApp(v) => Some(Stream::HerdrApp(v.stream())),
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

    /// Bytes as typed. The caller has just asked `occupied`, as for `paste` and `key`.
    pub(crate) async fn text(&self, text: &str) -> Result<(), String> {
        match self {
            View::Herdr(v) => v.text(text).await,
            View::Tmux(v) => v.text(text).await,
            View::Orca(v) => v.text(text).await,
            View::HerdrApp(v) => v.typed(),
        }
    }

    /// Bracketed when the program in the pane asked for bracketed paste.
    pub(crate) async fn paste(&self, text: &str) -> Result<(), String> {
        match self {
            View::Herdr(v) => v.paste(text).await,
            View::Tmux(v) => v.paste(text).await,
            View::Orca(v) => v.paste(text).await,
            View::HerdrApp(v) => v.typed(),
        }
    }

    /// `up`, `down`, `left` or `right`, encoded for the pane's cursor-key mode.
    pub(crate) async fn key(&self, key: &str) -> Result<(), String> {
        match self {
            View::Herdr(v) => v.key(key).await,
            View::Tmux(v) => v.key(key).await,
            View::Orca(v) => v.key(key).await,
            View::HerdrApp(v) => v.typed(),
        }
    }

    /// The last `lines` of output, all that a request reads when none are named.
    pub(crate) async fn history(&self, lines: Option<u32>) -> Result<String, String> {
        let lines = lines.unwrap_or(HISTORY).clamp(1, HISTORY);
        match self {
            View::Herdr(v) => v.history(lines).await,
            View::Tmux(v) => v.history(lines).await,
            View::Orca(_) => Err("Orca gives no readable history".into()),
            View::HerdrApp(_) => Err("Herdr App's screen is only read here: no history".into()),
        }
    }

    /// Holds the pane at this size until the `Fit` is dropped.
    pub(crate) async fn fit(&self, size: (u16, u16)) -> Option<Fit> {
        match self {
            View::Herdr(v) => v.fit(size).await,
            View::Tmux(v) => v.fit(size).await,
            View::Orca(_) | View::HerdrApp(_) => None,
        }
    }
}

/// A whole screen of plain text as one frame, at the largest size seen so far, so the page's
/// terminal is not resized with every read. `None`: it is what `shown` already has.
pub(super) fn plain_frame(
    lines: &[String],
    size: &mut (u16, u16),
    shown: &mut Vec<u8>,
) -> Option<String> {
    let widest = lines.iter().map(|l| width(l)).max().unwrap_or(0);
    let fits = |n: usize| u16::try_from(n).unwrap_or(u16::MAX).min(500);
    let grown = (size.0.max(fits(widest)), size.1.max(fits(lines.len())));
    // Cursor off: where it is, the read does not say.
    let bytes = format!("\u{1b}[?25l\u{1b}[H\u{1b}[2J{}", lines.join("\r\n")).into_bytes();
    if bytes == *shown && grown == *size {
        return None;
    }
    *size = grown;
    let frame = serde_json::json!({
        "type": "terminal.frame", "width": grown.0, "height": grown.1,
        "bytes": base64(&bytes),
    });
    *shown = bytes;
    Some(frame.to_string())
}

/// Columns a line takes, erring wide: too wide a screen only has room to spare.
fn width(line: &str) -> usize {
    line.chars()
        .map(|c| match u32::from(c) {
            0x1100..=0x115F | 0x2E80..=0xA4CF | 0xAC00..=0xD7A3 | 0xF900..=0xFAFF => 2,
            0xFF00..=0xFF60 | 0x1F300..=0x1FAFF | 0x20000..=0x3FFFD => 2,
            _ => 1,
        })
        .sum()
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_wide_character_takes_two_columns() {
        assert_eq!(width("─漢a"), 4);
    }
}
