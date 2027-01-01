//! tmux behind `mux/view.rs`, on the fleet's own server only. Output is a control mode client
//! nothing is written to (`tmux -C attach -f ignore-size`: it leaves the window's size alone;
//! `-r` on a tmux without `-f`, see `Can`): its first
//! commands give the screen as it is, in order with the `%output` that follows. A pane is used
//! only while its window carries the fleet's mark and it carries the agent's name, and it is
//! the same pane of the same server as at the start: a restarted server hands out `%0` again.

use std::sync::Arc;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};

use tokio::io::{AsyncBufReadExt, BufReader, Split};
use tokio::process::{ChildStdin, ChildStdout, Command};

use super::{OPT_FLEET, OPT_NAME, Tmux, agent_proc, key_name, scrubbed, still_under};
use crate::mux::view::{DETACHED, Fault, Fit, Held, Output, Proof, base64};

/// Runs a control client until the hub's pipe closes, then ends it: it can outlive its closed
/// pipes while output waits in it. A tmux client hands its stdin to the server, which makes it
/// non-blocking, so it gets a pipe of its own and another process waits on the hub's. `kill 0`
/// is this wrapper's process group alone (`process_group(0)`).
const WATCHED: &str = r#"exec 3<&0
{ cat <&3 >/dev/null; kill 0; } | "$@" 3<&- &"#;

/// The window option of a held size: its holder's pid and the size to give back.
const OPT_FIT: &str = "@fleet_fit";

/// The pane's occupant and state, one line. The name is last: only it may hold a tab.
const ROW_FMT: &str = "#{pane_id}|~|#{pid}|~|#{pane_pid}|~|#{pane_dead}|~|#{@fleet}|~|#{pane_in_mode}|~|#{pane_synchronized}|~|#{pane_width}|~|#{pane_height}|~|#{window_width}|~|#{window_height}|~|#{window_id}|~|#{@fleet_name}";

/// What the first frame needs besides the screen itself.
const SCREEN_FMT: &str = "#{pane_width} #{pane_height} #{cursor_x} #{cursor_y} #{cursor_flag} #{alternate_on} #{scroll_region_upper} #{scroll_region_lower}";

/// Holds window `$2` of server `$1` at `$3` × `$4` until stdin closes, then gives it the size it
/// had. That size is in the window's mark too, for the next hold should this shell be killed. A
/// window a person has attached takes their size again when `window-size` is unset.
const HOLD: &str = r#"sock=$1 w=$2 cols=$3 rows=$4
t() { tmux -L "$sock" -f /dev/null "$@" </dev/null 2>/dev/null; }
no() { echo "{\"type\":\"terminal.closed\",\"reason\":\"$1\"}"; exit; }
read -r held width height <<END
$(t show-options -wqv -t "$w" @fleet_fit)
END
if [ -n "$held" ]; then
  kill -0 "$held" 2>/dev/null && no "another page holds the pane at its size"
else
  read -r width height <<END
$(t display-message -p -t "$w" '#{window_width} #{window_height}')
END
fi
t set-option -w -t "$w" @fleet_fit "$$ $width $height" || no "the pane is closed"
back() {
  t resize-window -t "$w" -x "$width" -y "$height"
  t set-option -wu -t "$w" window-size
  t set-option -wu -t "$w" @fleet_fit
}
trap back EXIT
trap exit HUP INT TERM
trap '' PIPE
t resize-window -t "$w" -x "$cols" -y "$rows" || no "tmux would not resize the window"
cat >/dev/null"#;

struct Row {
    server: u32,
    pid: u32,
    dead: bool,
    fleet: bool,
    in_mode: bool,
    synchronized: bool,
    pane: (u16, u16),
    window: (u16, u16),
    window_id: String,
    name: String,
}

impl Row {
    fn parse(line: &str) -> Option<(&str, Row)> {
        let f: Vec<&str> = line.splitn(13, super::SEP).collect();
        if f.len() < 13 {
            return None;
        }
        let row = Row {
            server: f[1].parse().ok()?,
            pid: f[2].parse().ok()?,
            dead: f[3] == "1",
            fleet: f[4] == "1",
            in_mode: f[5] != "0",
            synchronized: f[6] != "0",
            pane: (f[7].parse().ok()?, f[8].parse().ok()?),
            window: (f[9].parse().ok()?, f[10].parse().ok()?),
            window_id: f[11].into(),
            name: f[12].into(),
        };
        Some((f[0], row))
    }
}

/// The pane's row, from the session's own list: tmux answers some `-t` at a gone pane with
/// nothing, not an error. A row without the fleet's mark or the agent's name is refused.
async fn row(tmux: &Tmux, pane: &str, name: &str) -> Result<Row, Fault> {
    let target = tmux.target();
    let list = tmux
        .run(&["list-panes", "-s", "-t", &target, "-F", ROW_FMT])
        .await
        .map_err(|e| Fault::of_check(&e, "tmux", "no such session on the fleet's tmux server"))?;
    let row = list
        .lines()
        .filter_map(Row::parse)
        .find_map(|(id, row)| (id == pane).then_some(row))
        .ok_or("the pane is closed")?;
    if row.dead {
        return Err("the pane's program has exited".into());
    }
    if !row.fleet {
        return Err(format!("its window is not the fleet's: it has no {OPT_FLEET} mark").into());
    }
    if row.name != name {
        return Err(format!("the pane's {OPT_NAME} is not this agent").into());
    }
    Ok(row)
}

/// What the view does differently by the server's tmux, asked of the server itself: it may be
/// older than the `tmux` installed now.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Can {
    /// `paste-buffer -S`: from tmux 3.7 a paste without it arrives with its control characters
    /// spelled out (`^?` for Backspace), and an older tmux refuses the flag.
    verbatim_paste: bool,
    /// `attach-session -f` (tmux 3.2), to leave the window's size alone without `-r`: tmux 3.8a
    /// refuses `send-keys` from a command whose client it takes to be a read-only one, which
    /// stopped all typing into the session while the view was open.
    client_flags: bool,
    /// Pane options and a comparison in a format (tmux 3.0), with which the server itself types
    /// a call only once ([`Mark`]).
    marks: bool,
}

impl Can {
    /// From `list-commands`: `name (alias) [-flags] [-f flags] …`, a command a line.
    fn parse(commands: &str) -> Can {
        let usage = |name: &str| {
            commands
                .lines()
                .find(|l| l.split(' ').next() == Some(name))
                .unwrap_or_default()
        };
        // The first `[-…]` holds the flags that take no value.
        let paste = usage("paste-buffer")
            .split(' ')
            .find_map(|w| w.strip_prefix("[-"));
        Can {
            verbatim_paste: paste.is_some_and(|flags| flags.contains('S')),
            client_flags: usage("attach-session").contains("[-f flags]"),
            marks: (usage("set-option").split(' '))
                .find_map(|w| w.strip_prefix("[-"))
                .is_some_and(|flags| flags.contains('p')),
        }
    }

    async fn ask(tmux: &Tmux) -> Result<Can, String> {
        let Ok(commands) = tmux.run(&["list-commands"]).await else {
            return Err("tmux could not be asked what it can do".into());
        };
        let mut can = Can::parse(&commands);
        let compared = tmux.run(&["display-message", "-p", "#{>=:2,1}"]).await;
        can.marks &= compared.is_ok_and(|said| said.trim() == "1");
        Ok(can)
    }
}

/// The number of the last call this view typed, kept by the tmux server in an option of the pane
/// under a name of the view's own (#2879). Set in the command that types, which types nothing
/// when it is there already: a call whose answer was lost is made again without a guess.
struct Mark {
    tmux: Arc<Tmux>,
    pane: String,
    option: String,
    call: AtomicU64,
}

impl Mark {
    fn new(tmux: &Arc<Tmux>, pane: &str) -> Mark {
        Mark {
            tmux: tmux.clone(),
            pane: pane.into(),
            option: format!("@fleet_typed_{}", ulid::Ulid::new()),
            call: AtomicU64::new(0),
        }
    }

    /// The tmux command `types`, unless this call was typed already: then `else_`.
    fn once(&self, types: &[&str], else_: &[&str]) -> [String; 7] {
        let (pane, option) = (&self.pane, &self.option);
        // As long as any other: tmux compares them as text.
        let n = format!("{:020}", self.call.load(Ordering::Relaxed));
        [
            "if-shell".into(),
            "-F".into(),
            "-t".into(),
            pane.clone(),
            format!("#{{>=:#{{{option}}},{n}}}"),
            one_string(else_),
            format!(
                "{} ; {}",
                one_string(types),
                one_string(&["set-option", "-p", "-t", pane, option, &n])
            ),
        ]
    }
}

/// `words` as one string that tmux reads back as the same words: it parses a command inside a
/// command, where a bare `C-\` is another key.
fn one_string(words: &[&str]) -> String {
    let quoted = |w: &&str| format!("'{}'", w.replace('\'', r"'\''"));
    words.iter().map(quoted).collect::<Vec<_>>().join(" ")
}

impl Drop for Mark {
    fn drop(&mut self) {
        if *self.call.get_mut() == 0 {
            return;
        }
        let Ok(runtime) = tokio::runtime::Handle::try_current() else {
            return;
        };
        let (tmux, pane) = (self.tmux.clone(), std::mem::take(&mut self.pane));
        let option = std::mem::take(&mut self.option);
        runtime.spawn(async move {
            let _ = (tmux.run(&["set-option", "-p", "-u", "-t", &pane, &option])).await;
        });
    }
}

#[derive(Clone)]
pub(crate) struct View {
    tmux: Arc<Tmux>,
    pane: String,
    name: String,
    server: u32,
    pid: u32,
    /// What `server` can.
    can: Can,
    mark: Arc<Mark>,
    /// The agent found in the pane, 0 before the first one: asked about first.
    agent: Arc<AtomicU32>,
}

impl View {
    pub(crate) fn is_same(&self, other: &View) -> bool {
        (self.server, self.pid, &self.pane) == (other.server, other.pid, &other.pane)
    }

    pub(crate) async fn find(
        instance: &str,
        session: &str,
        pane: &str,
        name: &str,
    ) -> Result<View, String> {
        // A pane id is `%` and digits: nothing else reaches a tmux target.
        let digits = pane.strip_prefix('%').unwrap_or_default();
        if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
            return Err("its pane is no tmux pane".into());
        }
        let tmux = Arc::new(Tmux::new(instance, session).map_err(|e| e.to_string())?);
        let row = row(&tmux, pane, name).await?;
        let can = Can::ask(&tmux).await?;
        Ok(View {
            mark: Arc::new(Mark::new(&tmux, pane)),
            tmux,
            pane: pane.into(),
            name: name.into(),
            server: row.server,
            pid: row.pid,
            can,
            agent: Arc::default(),
        })
    }

    async fn row(&self) -> Result<Row, Fault> {
        let row = row(&self.tmux, &self.pane, &self.name).await?;
        if (row.server, row.pid) != (self.server, self.pid) {
            return Err("the pane was replaced".into());
        }
        Ok(row)
    }

    pub(crate) async fn occupied(&self) -> Result<(), Fault> {
        let row = self.row().await?;
        // Keys would run copy mode's commands, not reach the agent.
        if row.in_mode {
            return Err("the pane is in tmux's copy mode".into());
        }
        // Keys would reach every pane of the window.
        if row.synchronized {
            return Err("its window has synchronize-panes on".into());
        }
        if still_under(row.pid, self.agent.load(Ordering::Relaxed)) {
            return Ok(());
        }
        let table = tokio::task::spawn_blocking(crate::kill::names).await;
        let table = table
            .ok()
            .and_then(Result::ok)
            .ok_or_else(|| Fault::new(Proof::Unsure, "the processes cannot be read"))?;
        let (agent, _) = agent_proc(&table, row.pid).ok_or("the agent left the pane")?;
        self.agent.store(agent, Ordering::Relaxed);
        Ok(())
    }

    pub(crate) async fn size(&self) -> Result<(u16, u16), Fault> {
        self.row().await.map(|r| r.pane)
    }

    /// A shell for a tmux that carries none of the host's pane env, in `/`.
    fn shell() -> Command {
        let mut sh = Command::new("sh");
        for k in scrubbed(std::env::vars_os().map(|(k, _)| k)) {
            sh.env_remove(k);
        }
        sh.current_dir("/").process_group(0);
        sh
    }

    pub(crate) async fn stream(&self) -> Option<Stream> {
        let target = self.tmux.target();
        // Nothing is ever written to this client: it only listens.
        let attach: &[&str] = if self.can.client_flags {
            &["-f", "ignore-size"]
        } else {
            &["-r"]
        };
        let mut args = vec![
            "observe",
            "tmux",
            "-L",
            &self.tmux.socket,
            "-f",
            "/dev/null",
            "-u",
            "-C",
            "attach-session",
        ];
        args.extend(attach);
        args.extend([
            "-t",
            &target,
            ";",
            "display-message",
            "-p",
            "-t",
            &self.pane,
            SCREEN_FMT,
            ";",
            "capture-pane",
            "-p",
            "-e",
            "-N",
            "-t",
            &self.pane,
        ]);
        let held = Held::start(Self::shell(), WATCHED, &args).await?;
        Some(Stream {
            _stdin: held.stdin,
            lines: held.stdout.split(b'\n'),
            output: format!("%output {} ", self.pane).into_bytes(),
            at: At::Attach(None),
        })
    }

    pub(crate) async fn fit(&self, (cols, rows): (u16, u16)) -> Option<Fit> {
        let row = self.row().await.ok()?;
        // The window stays as much larger than the pane as it is now.
        let cols = (cols + row.window.0.saturating_sub(row.pane.0)).to_string();
        let rows = (rows + row.window.1.saturating_sub(row.pane.1)).to_string();
        let args = [
            "fit",
            "sh",
            "-c",
            HOLD,
            OPT_FIT,
            &self.tmux.socket,
            &row.window_id,
            &cols,
            &rows,
        ];
        Held::start(Self::shell(), DETACHED, &args)
            .await
            .map(Fit::of)
    }

    /// `text` into the pane byte for byte, through a paste buffer of this call's own: no
    /// command line holds it, and tmux reads nothing in it.
    async fn send(&self, text: &str, bracketed: bool) -> Result<(), Fault> {
        static BUFFERS: AtomicU64 = AtomicU64::new(0);
        if text.is_empty() {
            return Ok(());
        }
        let buf = format!(
            "agent-fleet-view-{}-{}",
            std::process::id(),
            BUFFERS.fetch_add(1, Ordering::Relaxed)
        );
        let load = ["load-buffer", "-b", &buf, "-"];
        // `-r`: no newline is turned into Enter's byte. `-p`: bracketed if the program asked.
        let mut paste = vec!["paste-buffer", "-d", "-r", "-b", &buf, "-t", &self.pane];
        if bracketed {
            paste.push("-p");
        }
        // Keys are control characters: none is to be spelled out.
        if self.can.verbatim_paste {
            paste.push("-S");
        }
        let once;
        let once: Vec<&str> = if self.can.marks {
            once = (self.mark).once(&paste, &["delete-buffer", "-b", &buf]);
            once.iter().map(String::as_str).collect()
        } else {
            paste
        };
        if let Err(e) = self.tmux.run_then(&load, &once, Some(text)).await {
            // What was typed must not stay in the server.
            let _ = self.tmux.run(&["delete-buffer", "-b", &buf]).await;
            return Err(Fault::of_write(&e, "tmux"));
        }
        Ok(())
    }

    /// What is typed from here on is another call; until then it is the same one, tried again.
    /// Whether tmux types a call only once, however often it is tried.
    pub(crate) fn new_call(&self) -> bool {
        self.mark.call.fetch_add(1, Ordering::Relaxed);
        self.can.marks
    }

    pub(crate) async fn text(&self, text: &str) -> Result<(), Fault> {
        self.send(text, false).await
    }

    pub(crate) async fn paste(&self, text: &str) -> Result<(), Fault> {
        self.send(text, true).await
    }

    pub(crate) async fn key(&self, key: &str) -> Result<(), Fault> {
        let key = key_name(key).map_err(|_| "tmux has no such key")?;
        let send = ["send-keys", "-t", &self.pane, &key];
        let once;
        let once: Vec<&str> = if self.can.marks {
            once = self.mark.once(&send, &[]);
            once.iter().map(String::as_str).collect()
        } else {
            send.to_vec()
        };
        self.tmux
            .run(&once)
            .await
            .map(|_| ())
            .map_err(|e| Fault::of_write(&e, "tmux"))
    }

    /// What the pane shows now, as plain text.
    pub(crate) async fn screen(&self) -> anyhow::Result<String> {
        self.tmux
            .run(&["capture-pane", "-p", "-t", &self.pane])
            .await
    }

    /// The last `lines`, and whether none are the program's above the screen: on the alternate
    /// screen tmux keeps nothing of it there (#3253), and what stands above is from before it, so
    /// that is left out.
    pub(crate) async fn history(&self, lines: u32) -> Result<(String, bool), String> {
        self.row().await?;
        let could_not = |_| "tmux could not read the pane".to_string();
        let on = ["display-message", "-p", "-t", &self.pane, "#{alternate_on}"];
        let alternate = self.tmux.run(&on).await.map_err(could_not)?.trim() == "1";
        // `-S 0` is the screen's first row.
        let from = format!("-{}", if alternate { 0 } else { lines });
        let args = [
            "-u",
            "capture-pane",
            "-p",
            "-e",
            "-S",
            &from,
            "-t",
            &self.pane,
        ];
        let text = self.tmux.run(&args).await.map_err(could_not)?;
        Ok((text.trim_end_matches('\n').into(), alternate))
    }
}

/// Where a control client is: its three commands answer in order, each as one block, and only
/// then does `%output` follow what the screen already held. `Option<Vec<u8>>` is the guard that
/// ends the open block.
enum At {
    /// `attach-session`'s block.
    Attach(Option<Vec<u8>>),
    /// `display-message`'s block.
    Screen(Option<Vec<u8>>, Option<String>),
    /// `capture-pane`'s block.
    Capture(Option<Vec<u8>>, String, Vec<Vec<u8>>),
    Live(u16, u16),
}

pub(crate) struct Stream {
    _stdin: ChildStdin,
    lines: Split<BufReader<ChildStdout>>,
    /// How this pane's output lines start.
    output: Vec<u8>,
    at: At,
}

impl Stream {
    /// Cancel safe: `next_segment` is, and what is read is kept in `at`.
    pub(crate) async fn next(&mut self) -> Output {
        loop {
            let Ok(Some(line)) = self.lines.next_segment().await else {
                return Output::Gone("tmux ended the stream".into());
            };
            match self.hear(line) {
                Ok(Some(frame)) => return Output::Frame(frame),
                Ok(None) => {}
                Err(why) => return Output::Gone(why),
            }
        }
    }

    /// One line of the client; `Some` is a frame for the page.
    fn hear(&mut self, line: Vec<u8>) -> Result<Option<String>, String> {
        let failed = || "tmux could not show the pane".to_string();
        if let At::Live(cols, rows) = self.at {
            if line.starts_with(b"%exit") {
                return Err("the pane closed".into());
            }
            return Ok(line
                .strip_prefix(self.output.as_slice())
                .map(|data| frame(cols, rows, &unescaped(data))));
        }
        let open = match &mut self.at {
            At::Attach(end) | At::Screen(end, _) | At::Capture(end, ..) => end,
            At::Live(..) => return Ok(None),
        };
        let Some(end) = open.as_ref() else {
            if let Some(words) = line.strip_prefix(b"%begin ") {
                // A block's end repeats its begin's words, which no screen line can guess.
                *open = Some([b"%end ", words].concat());
            } else if line.starts_with(b"%exit") {
                return Err(failed());
            }
            return Ok(None);
        };
        if line.strip_prefix(b"%error ") == end.strip_prefix(b"%end ") {
            return Err(failed());
        }
        if line != *end {
            match &mut self.at {
                At::Screen(_, screen) => *screen = String::from_utf8(line).ok(),
                At::Capture(_, _, seen) => seen.push(line),
                At::Attach(_) | At::Live(..) => {}
            }
            return Ok(None);
        }
        match std::mem::replace(&mut self.at, At::Attach(None)) {
            At::Attach(_) => self.at = At::Screen(None, None),
            At::Screen(_, screen) => {
                self.at = At::Capture(None, screen.ok_or_else(failed)?, Vec::new())
            }
            At::Capture(_, screen, seen) => {
                let (cols, rows, first) = first_frame(&screen, &seen).ok_or_else(failed)?;
                self.at = At::Live(cols, rows);
                return Ok(Some(frame(cols, rows, &first)));
            }
            At::Live(cols, rows) => self.at = At::Live(cols, rows),
        }
        Ok(None)
    }
}

/// The screen as bytes for a terminal of its size, with the cursor, the screen buffer and the
/// scroll region the program's next output counts on.
fn first_frame(screen: &str, lines: &[Vec<u8>]) -> Option<(u16, u16, Vec<u8>)> {
    let f: Vec<u16> = screen
        .split(' ')
        .map(|n| n.parse().ok())
        .collect::<Option<_>>()?;
    let [cols, rows, x, y, shown, alternate, top, bottom] = f[..] else {
        return None;
    };
    let buffer: &[u8] = if alternate == 1 {
        b"\x1b[?1049h"
    } else {
        b"\x1b[?1049l"
    };
    let mut out = [buffer, b"\x1b[r\x1b[0m\x1b[H\x1b[2J"].concat();
    out.extend(lines.join(&b"\r\n"[..]));
    let cursor = if shown == 1 { "h" } else { "l" };
    out.extend(
        format!(
            "\x1b[0m\x1b[{};{}r\x1b[{};{}H\x1b[?25{cursor}",
            top + 1,
            bottom + 1,
            y + 1,
            x + 1
        )
        .bytes(),
    );
    Some((cols, rows, out))
}

/// `%output` writes a control byte and a backslash as `\ooo`; everything else is as it was.
fn unescaped(data: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(data.len());
    let mut rest = data;
    while let Some((&b, after)) = rest.split_first() {
        match after {
            [a @ b'0'..=b'3', c @ b'0'..=b'7', d @ b'0'..=b'7', tail @ ..] if b == b'\\' => {
                out.push((a - b'0') * 64 + (c - b'0') * 8 + (d - b'0'));
                rest = tail;
            }
            _ => {
                out.push(b);
                rest = after;
            }
        }
    }
    out
}

/// A frame as herdr's `observe` writes one.
fn frame(cols: u16, rows: u16, bytes: &[u8]) -> String {
    serde_json::json!({
        "type": "terminal.frame", "width": cols, "height": rows, "bytes": base64(bytes),
    })
    .to_string()
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    #[test]
    fn what_a_tmux_can_is_read_from_its_list_of_commands() {
        let newer = "attach-session (attach) [-dErx] [-c working-directory] [-f flags] [-t target-session]\n\
                     paste-buffer (pasteb) [-dprS] [-s separator] [-b buffer-name] [-t target-pane]\n\
                     set-option (set) [-aFgopqsuUw] [-t target-pane] option [value]";
        let can = |verbatim_paste, client_flags, marks| Can {
            verbatim_paste,
            client_flags,
            marks,
        };
        assert_eq!(Can::parse(newer), can(true, true, true));
        let older = newer.replace("[-dprS]", "[-dpr]");
        assert_eq!(Can::parse(&older), can(false, true, true));
        let oldest = (older.replace(" [-f flags]", "")).replace("[-aFgopqsuUw]", "[-aFgosquw]");
        assert_eq!(Can::parse(&oldest), can(false, false, false));
    }

    /// Every key arrives as the same bytes from a command inside a command as from arguments.
    #[tokio::test]
    async fn a_key_typed_once_is_the_key_that_was_named() {
        let has = std::process::Command::new("tmux").arg("-V").output();
        if has.is_err() {
            assert!(std::env::var_os("AGENT_FLEET_REQUIRE_TMUX").is_none());
            eprintln!("tmux unavailable: skipped");
            return;
        }
        let (dir, watch) = (
            tempfile::tempdir().unwrap(),
            crate::test_watch::Watch::new(),
        );
        watch.folder(dir.path());
        let instance = format!("keys{}", std::process::id());
        let tmux = Arc::new(Tmux::new(&instance, "s").unwrap());
        watch.tmux_named(&tmux.socket);
        let file = dir.path().join("got");
        let reads = format!("stty raw -echo; echo ready; cat > '{}'", file.display());
        let new = [
            "new-session",
            "-d",
            "-P",
            "-F",
            "#{pane_id}",
            "-s",
            "s",
            &reads,
        ];
        let pane = tmux.run(&new).await.unwrap().trim().to_string();
        let got = async |len: usize| {
            for _ in 0..500 {
                let got = std::fs::read(&file).unwrap_or_default();
                if got.len() >= len {
                    return got;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            panic!("the pane did not get {len} bytes");
        };
        while !(tmux.run(&["capture-pane", "-p", "-t", &pane]).await)
            .unwrap()
            .contains("ready")
        {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let mark = Mark::new(&tmux, &pane);
        let controls = (' '..='~').map(|c| format!("ctrl+{c}"));
        let named = [
            "enter",
            "escape",
            "tab",
            "backspace",
            "up",
            "down",
            "left",
            "right",
        ];
        for key in controls.chain(named.map(String::from)) {
            let name = key_name(&key).unwrap();
            let send = ["send-keys", "-t", &pane, &name];
            // An `x` ends each, so none is taken for the start of the next.
            let end = ["send-keys", "-t", &pane, "x"];
            let mut ways = Vec::new();
            for once in [false, true] {
                let before = got(0).await.len();
                mark.call.fetch_add(1, Ordering::Relaxed);
                let inner = mark.once(&send, &[]);
                let inner: Vec<&str> = inner.iter().map(String::as_str).collect();
                let how = if once { &inner[..] } else { &send[..] };
                tmux.run_then(how, &end, None).await.unwrap();
                let mut all = got(before + 1).await;
                while !all.ends_with(b"x") || all.len() < before + 2 {
                    all = got(all.len() + 1).await;
                }
                ways.push(all[before..].to_vec());
            }
            assert_eq!(ways[0], ways[1], "{key}");
            if key == "ctrl+\\" {
                assert_eq!(ways[1], b"\x1cx");
            }
        }
        tmux.run(&["kill-server"]).await.unwrap();
    }

    #[test]
    fn output_is_unescaped_and_base64_pads() {
        assert_eq!(
            unescaped(br"a\033[31m\134 \015\012\1"),
            b"a\x1b[31m\\ \r\n\\1"
        );
        assert_eq!(base64(b""), "");
        assert_eq!(base64(b"f"), "Zg==");
        assert_eq!(base64(b"fo"), "Zm8=");
        assert_eq!(base64(b"foobar"), "Zm9vYmFy");
        assert_eq!(base64(&[0xff, 0xfe, 0xfd]), "//79");
    }
}
