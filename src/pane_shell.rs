//! What is typed into a pane's shell and how it is known to have arrived: a line, ctrl-c, the
//! confirmations, whether a started program is there, and the screen's last lines.

use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use anyhow::{Context, Result, anyhow};
use serde_json::json;

use crate::mux::{Mux, herdr_call};

pub(crate) const INPUT_SETTLE: Duration = Duration::from_millis(250);

pub(crate) const INPUT_RETRY_WAIT: Duration = Duration::from_millis(100);

pub(crate) const CONFIRM_TRIES: u32 = 5;

/// Between two looks for a started program.
pub(crate) const LOOK_WAIT: Duration = Duration::from_secs(if cfg!(test) { 0 } else { 2 });

/// `line` typed into the pane's shell as one input submission. One submission keeps a terminal
/// control reply from landing between the text and Enter. The caller retries: permanent herdr
/// API errors must not hide inside a retry loop here.
pub(crate) async fn pane_input(sock: &Mux, pane: &str, line: &str) -> Result<()> {
    herdr_call(
        sock,
        "pane.send_input",
        json!({ "pane_id": pane, "text": line, "keys": ["enter"] }),
    )
    .await
    .map(|_| ())
}

/// An error a retry cannot fix: the pane or method is gone, or herdr rejected the request shape.
pub(crate) fn permanent_pane_error(e: &anyhow::Error) -> bool {
    let s = e.to_string();
    [
        "pane_not_found",
        "unknown_method",
        "invalid_params",
        "invalid_key",
        "invalid_request",
        // Orca's (`mux/orca.rs`): its terminal is gone.
        "terminal_not_found",
    ]
    .iter()
    .any(|code| s.contains(code))
}

pub(crate) async fn pane_ctrl_c(sock: &Mux, pane: &str) -> Result<()> {
    herdr_call(
        sock,
        "pane.send_keys",
        json!({ "pane_id": pane, "keys": ["ctrl+c"] }),
    )
    .await
    .map(|_| ())
}

/// ctrl-c is load-bearing cleanup, so a transient submission failure is retried and a permanent
/// one fails fast; its success is never silently ignored.
pub(crate) async fn pane_ctrl_c_retried(sock: &Mux, pane: &str) -> Result<()> {
    let mut err = anyhow!("pane.send_keys never ran");
    for _ in 0..CONFIRM_TRIES {
        match pane_ctrl_c(sock, pane).await {
            Ok(()) => return Ok(()),
            Err(e) if permanent_pane_error(&e) => {
                return Err(e.context("ctrl-c rejected permanently"));
            }
            Err(e) => {
                err = e;
                tokio::time::sleep(INPUT_RETRY_WAIT).await;
            }
        }
    }
    Err(err.context("ctrl-c never reached the pane"))
}

/// ctrl-c, and proof that the shell took it and reads again, before the next command is typed
/// (#2237): a line that arrives with the ctrl-c is dropped by `dash` and loses its first
/// character in `bash`. The proof is a confirmed line with no setup of its own, so it leaves
/// nothing behind; the ctrl-c clears what stood half typed on the line, such as a terminal's
/// late reply. A missing proof is typed again with no further ctrl-c, which would open the same
/// gap. Each call has markers of its own: an earlier call's sum may still be on the screen.
/// Call it only where the shell is known to be in front: a program there would get the proof
/// lines as messages.
pub(crate) async fn pane_interrupt(sock: &Mux, pane: &str, agent: &str) -> Result<()> {
    static CALLS: AtomicU64 = AtomicU64::new(0);
    let use_ = format!("interrupt {}", CALLS.fetch_add(1, Ordering::Relaxed));
    pane_ctrl_c_retried(sock, pane).await?;
    tokio::time::sleep(INPUT_SETTLE).await;
    let mut err = anyhow!("the proof after ctrl-c never ran");
    for attempt in 0..CONFIRM_TRIES {
        let (marker, proof) = arithmetic_confirmation(agent, &use_, attempt, "");
        match pane_input(sock, pane, &proof).await {
            Err(e) if permanent_pane_error(&e) => {
                return Err(e.context("the proof after ctrl-c rejected permanently"));
            }
            Err(e) => {
                err = e;
                tokio::time::sleep(INPUT_RETRY_WAIT).await;
                continue;
            }
            Ok(()) => {}
        }
        match pane_wait_marker(sock, pane, &marker).await {
            Ok(()) => return Ok(()),
            Err(e) if permanent_pane_error(&e) => {
                return Err(e.context("the proof after ctrl-c rejected permanently"));
            }
            Err(e) => err = e,
        }
    }
    Err(err.context("the pane's shell never answered after ctrl-c"))
}

/// Whether the pane's shell is alone in its foreground, by the pane's processes. `None` where
/// the multiplexer cannot tell (tmux, Orca) or does not answer.
pub(crate) async fn shell_alone(sock: &Mux, pane: &str) -> Option<bool> {
    let got = herdr_call(sock, "pane.process_info", json!({ "pane_id": pane }))
        .await
        .ok()?;
    let info = &got["process_info"];
    let shell = info["shell_pid"].as_u64()?;
    Some(info["foreground_process_group_id"].as_u64()? == shell)
}

/// Whether the pane's shell is in front of it, so that a key would reach the shell (#3290).
/// As `shell_alone`, and where the multiplexer names the shell alone (tmux, Orca) the system
/// says what is in front of its terminal; a shell pid that is gone counts as bare. `None`: it
/// cannot be told. Asked again twice before that answer.
pub(crate) async fn at_bare_shell(sock: &Mux, pane: &str) -> Option<bool> {
    for look in 0..3 {
        if look > 0 {
            tokio::time::sleep(INPUT_RETRY_WAIT).await;
        }
        let Ok(got) = herdr_call(sock, "pane.process_info", json!({ "pane_id": pane })).await
        else {
            continue;
        };
        let info = &got["process_info"];
        let Some(shell) = info["shell_pid"].as_u64() else {
            continue;
        };
        if let Some(front) = info["foreground_process_group_id"].as_u64() {
            return Some(front == shell);
        }
        let Ok(pid) = u32::try_from(shell) else {
            continue;
        };
        if let Some(front) = crate::platform::terminal_front(pid) {
            return Some(u64::from(front) == shell);
        }
        if !crate::scan::alive(pid) {
            return Some(true);
        }
    }
    None
}

/// `screen` without every line that holds text of `brief`: the whole line, a wrapped or cut
/// piece of it, or a line of the brief behind a prompt or a border. Only letters and digits
/// are compared.
pub(crate) fn without_brief(screen: &str, brief: &str) -> String {
    const PIECE: usize = 12;
    let plain = |s: &str| {
        s.chars()
            .filter(|c| c.is_alphanumeric())
            .collect::<String>()
    };
    let whole = plain(brief);
    let lines: Vec<String> = brief.lines().map(plain).filter(|l| l.len() >= 4).collect();
    screen
        .lines()
        .filter(|l| {
            let l = plain(l);
            let chars: Vec<char> = l.chars().collect();
            l.is_empty()
                || !(whole.contains(&l)
                    || lines.iter().any(|b| l.contains(b.as_str()))
                    || chars
                        .windows(PIECE)
                        .any(|w| whole.contains(&w.iter().collect::<String>())))
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// True when a program just typed into the pane's shell is not there: the shell is alone at
/// once, and again in two more looks in a row. Never read off the screen. A program seen, or
/// processes that cannot be told, is false: it may be running.
pub(crate) async fn program_missing(sock: &Mux, pane: &str) -> bool {
    for look in 0..3 {
        if look > 0 {
            tokio::time::sleep(LOOK_WAIT).await;
        }
        if shell_alone(sock, pane).await != Some(true) {
            return false;
        }
    }
    true
}

/// The refusal for a program that is not there after its one new try.
pub(crate) async fn not_started(sock: &Mux, pane: &str) -> String {
    format!(
        "the program did not start or ended at once; the pane's last lines:\n{}",
        screen_tail(sock, pane).await.trim_end()
    )
}

pub(crate) async fn pane_wait_marker(sock: &Mux, pane: &str, marker: &str) -> Result<()> {
    herdr_call(
        sock,
        "pane.wait_for_output",
        json!({
            "pane_id": pane,
            "source": "recent_unwrapped",
            "lines": 80,
            "match": { "type": "substring", "value": marker },
            "timeout_ms": 2_000,
        }),
    )
    .await
    .map(|_| ())
}

/// A confirmation whose output is arithmetic the shell performs, never text the typed command
/// already contains. Split-string output can survive exactly the corruption it is meant to catch
/// (two quoted halves losing their separating space still print the same concatenation); the sum
/// cannot: the echoed command holds only the operands, and losing or corrupting the operator or an
/// operand yields a different number or no output. A setup may add parameter expansions that make
/// the arithmetic invalid unless the required shell state really holds, so a command separator
/// smuggled in by a terminal reply cannot detach the confirmation from that state. Markers depend
/// on the agent, use and attempt, so an old line is vanishingly unlikely to satisfy a new wait.
pub(crate) fn arithmetic_confirmation(
    agent: &str,
    use_: &str,
    attempt: u32,
    arithmetic_guard: &str,
) -> (String, String) {
    let mut hash = 0xcbf29ce484222325u64;
    for b in agent
        .bytes()
        .chain(use_.bytes())
        .chain(attempt.to_be_bytes())
    {
        hash ^= u64::from(b);
        hash = hash.wrapping_mul(0x100000001b3);
    }
    let target = 1_000_000_000_000_000 + hash % 7_000_000_000_000_000;
    let left = target / 2 + 123_457;
    let right = target - left;
    (
        target.to_string(),
        format!("command printf '%s\\n' \"$(({left} + {right}{arithmetic_guard}))\""),
    )
}

/// The last non-blank lines of the pane's visible screen: a brief that never lands names its own
/// cause (a dialog, a login, a crash) in `spawn.result`.
/// At most `LINES` lines and `BYTES` bytes (its end kept), so the failure's 4 KiB `tail` still
/// holds the cause in front of it: a 200-column rule of `─` is 600 bytes.
pub(crate) async fn screen_tail(sock: &Mux, pane: &str) -> String {
    const LINES: usize = 15;
    const BYTES: usize = 2048;
    match screen_text(sock, pane).await {
        Ok(text) => {
            let lines: Vec<&str> = text
                .lines()
                .map(str::trim_end)
                .filter(|l| !l.is_empty())
                .collect();
            if lines.is_empty() {
                return "(the screen is blank)".into();
            }
            let screen = lines[lines.len().saturating_sub(LINES)..].join("\n");
            if screen.len() <= BYTES {
                return screen;
            }
            format!("…{}", crate::cmdline::tail_bytes(&screen, BYTES))
        }
        Err(e) => format!("(unreadable: {e:#})"),
    }
}

/// The pane's whole visible screen, plain text; an error when herdr cannot read it.
pub(crate) async fn screen_text(sock: &Mux, pane: &str) -> Result<String> {
    let v = herdr_call(
        sock,
        "pane.read",
        json!({ "pane_id": pane, "source": "visible", "strip_ansi": true }),
    )
    .await?;
    v["read"]["text"]
        .as_str()
        .map(str::to_string)
        .context("no read.text in herdr's reply")
}

/// #2237, with a real `/bin/sh` on a terminal of the test's own. The proof is there because of
/// what was measured on Linux (<https://github.com/kirmalyshev/agent-fleet/issues/2237>): `dash`
/// drops a line that arrives with the ctrl-c, and `bash` on a terminal loses its first
/// character, 25 of 25. No test asserts that loss: it hangs on a gap of under half a
/// millisecond, and it is the shell's fault, not the fleet's.
#[cfg(test)]
mod interrupt_tests {
    use std::io::Read;
    use std::os::unix::process::CommandExt;
    use std::sync::{Arc, Mutex};

    use serde_json::{Value, json};
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    use tokio::net::UnixListener;

    use super::*;
    use crate::platform::pty::Pty;

    struct Shell {
        pty: Pty,
        child: std::process::Child,
        said: Arc<Mutex<Vec<u8>>>,
        /// A ctrl-c not yet typed: it goes right in front of the next line, with no gap.
        held: bool,
    }

    impl Drop for Shell {
        fn drop(&mut self) {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }

    impl Shell {
        fn start() -> Shell {
            let pty = Pty::open();
            let mut cmd = std::process::Command::new("/bin/sh");
            cmd.arg("-i")
                .env_clear()
                .env("PATH", "/usr/bin:/bin")
                .env("PS1", "$ ")
                .stdin(pty.side())
                .stdout(pty.side())
                .stderr(pty.side());
            // SAFETY: only async-signal-safe calls between fork and exec; 0 is the terminal.
            unsafe {
                cmd.pre_exec(|| {
                    // A test run in the background of a script ignores both, and the shell would
                    // hand that on: ctrl-c would end nothing it runs.
                    libc::signal(libc::SIGINT, libc::SIG_DFL);
                    libc::signal(libc::SIGQUIT, libc::SIG_DFL);
                    libc::setsid();
                    match libc::ioctl(0, libc::TIOCSCTTY as _, 0) {
                        -1 => Err(std::io::Error::last_os_error()),
                        _ => Ok(()),
                    }
                });
            }
            let child = cmd.spawn().unwrap();
            let said = Arc::new(Mutex::new(Vec::new()));
            let (mut from, to) = (pty.output(), said.clone());
            std::thread::spawn(move || {
                let mut buf = [0; 4096];
                while let Ok(n @ 1..) = from.read(&mut buf) {
                    to.lock().unwrap().extend_from_slice(&buf[..n]);
                }
            });
            Shell {
                pty,
                child,
                said,
                held: false,
            }
        }

        fn type_line(&mut self, line: &str) {
            if std::mem::take(&mut self.held) {
                self.pty.type_in("\u{3}");
            }
            self.pty.type_in(&format!("{line}\n"));
        }

        async fn says(said: &Mutex<Vec<u8>>, what: &str, within: Duration) -> bool {
            let end = tokio::time::Instant::now() + within;
            loop {
                if String::from_utf8_lossy(&said.lock().unwrap()).contains(what) {
                    return true;
                }
                if tokio::time::Instant::now() >= end {
                    return false;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        }
    }

    /// herdr's three calls, answered by the shell.
    async fn serve(shell: Arc<Mutex<Shell>>, listener: UnixListener) {
        while let Ok((s, _)) = listener.accept().await {
            let (rd, mut wr) = s.into_split();
            let Ok(Some(line)) = BufReader::new(rd).lines().next_line().await else {
                continue;
            };
            let req: Value = serde_json::from_str(&line).unwrap();
            let mut reply = json!({ "id": "fleet", "result": {} });
            match req["method"].as_str().unwrap() {
                "pane.process_info" => {
                    let pid = shell.lock().unwrap().child.id();
                    reply["result"] = json!({ "process_info": { "shell_pid": pid } });
                }
                "pane.send_keys" => shell.lock().unwrap().held = true,
                "pane.send_input" => {
                    let text = req["params"]["text"].as_str().unwrap();
                    shell.lock().unwrap().type_line(text);
                }
                _ => {
                    let said = shell.lock().unwrap().said.clone();
                    let what = req["params"]["match"]["value"].as_str().unwrap();
                    // As long as the caller asks, which is what herdr gives it.
                    let ms = req["params"]["timeout_ms"].as_u64().unwrap();
                    if !Shell::says(&said, what, Duration::from_millis(ms)).await {
                        reply["error"] = json!({ "code": "timeout", "message": "timeout" });
                    }
                }
            }
            wr.write_all(format!("{reply}\n").as_bytes()).await.unwrap();
        }
    }

    /// How often `what` stands on the terminal as a whole line. The prompt may stand before it:
    /// a line typed before the shell printed its prompt is echoed first, so the prompt lands on
    /// the output's line.
    fn lines_of(said: &Mutex<Vec<u8>>, what: &str) -> usize {
        let said = String::from_utf8_lossy(&said.lock().unwrap()).into_owned();
        said.split(['\r', '\n'])
            .filter(|l| l.trim_start_matches("$ ") == what)
            .count()
    }

    /// #3290, where the multiplexer names the shell alone (tmux, Orca): the system says what is
    /// in front. A script that stays, with the program it runs, is a program.
    #[tokio::test]
    async fn the_shell_is_seen_bare_only_when_no_program_is_in_front() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sock");
        let shell = Arc::new(Mutex::new(Shell::start()));
        tokio::spawn(serve(shell.clone(), UnixListener::bind(&path).unwrap()));
        let (sock, said) = (Mux::herdr(&path), shell.lock().unwrap().said.clone());
        let run = |line: &str| shell.lock().unwrap().type_line(line);
        let bare = |want: bool| {
            let sock = &sock;
            async move {
                for _ in 0..600 {
                    if at_bare_shell(sock, "p").await == Some(want) {
                        return true;
                    }
                    tokio::time::sleep(Duration::from_millis(100)).await;
                }
                false
            }
        };
        assert!(bare(true).await, "the shell at its prompt");
        // `cat` says it and stays: a word of the script's own comes before its program is in front,
        // and a ctrl-c between the two can be lost.
        let word = dir.path().join("word");
        std::fs::write(&word, "60001\n").unwrap();
        run(&format!("/bin/sh -c 'cat {} -; true'", word.display()));
        assert!(Shell::says(&said, "60001", Duration::from_secs(60)).await);
        assert!(bare(false).await, "a script that stays");
        shell.lock().unwrap().pty.type_in("\u{3}");
        assert!(bare(true).await, "and gone again");
        run("echo $((1+50000))");
        assert!(Shell::says(&said, "50001", Duration::from_secs(60)).await);
    }

    #[test]
    fn no_line_of_the_brief_is_quoted() {
        let brief = "Fix the parser of the config.\nRun: the tests\nok";
        let screen = "> Fix the parser of\n> the config.\n│ Run: the tests │\nok\n\
                      sh: 1: Fix the parser of the config.: not found\nsh: bye\n$ ";
        assert_eq!(without_brief(screen, brief), "sh: bye\n$ ");
    }

    #[tokio::test]
    async fn a_command_typed_after_the_proof_runs_once_and_whole() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sock");
        let shell = Arc::new(Mutex::new(Shell::start()));
        tokio::spawn(serve(shell.clone(), UnixListener::bind(&path).unwrap()));
        let (sock, said) = (Mux::herdr(&path), shell.lock().unwrap().said.clone());
        let run = |line: &str| shell.lock().unwrap().type_line(line);
        // For what must come: a long limit costs nothing when all is well.
        let comes = Duration::from_secs(60);
        run("echo $((1+40000))");
        assert!(Shell::says(&said, "40001", comes).await, "the shell is up");

        for n in 1..=5 {
            pane_interrupt(&sock, "p", "w").await.unwrap();
            run(&format!("echo $(({n}+7000000000))"));
            let sum = (7_000_000_000u64 + n).to_string();
            assert!(Shell::says(&said, &sum, comes).await, "try {n} never ran");
            // The shell runs lines in order: once this later one has run, so has any second
            // copy of the one before.
            run(&format!("echo $(({n}+8000000000))"));
            let last = (8_000_000_000u64 + n).to_string();
            assert!(
                Shell::says(&said, &format!("{last}\r"), comes).await,
                "try {n}"
            );
            assert_eq!(lines_of(&said, &sum), 1, "try {n}");
        }
    }
}
