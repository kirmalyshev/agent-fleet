//! Driving a pane: shell input, ctrl-c, the readiness probe and the confirmed setup lines, the
//! agent start, the brief's send, and reading the screen.

use std::collections::BTreeMap;
use std::path::Path;
use std::time::Duration;

use anyhow::{Context, Result, anyhow};
use serde_json::json;

use super::{Profile, blocking_screen, expand_tilde, input_box_shows, input_box_wait};
use crate::event::*;
use crate::host::Host;
use crate::mux::{FirstRun, Mux, herdr_call};
use crate::program::Program;
use crate::program::start::{BeforeBrief, before_brief};

/// How early the kernel takes an agent when memory runs out (`oom_score_adj`, 0 to 1000): before
/// the hub, the host, the multiplexer and the person's own programs, which stay at or near 0.
const AGENT_SCORE: u32 = 500;
/// An agent's command goes before the agent's program, so that the program survives it.
const COMMAND_SCORE: u32 = 800;
/// In the host's data folder: what a program's shell runs before each of its commands.
const COMMAND_ENV: &str = "command-env.sh";

/// What a pane's `agent-fleet` needs to know who it is. A herdr pane's CLI asks herdr (its
/// `HERDR_*` env); an Orca or tmux pane has no such env, so it is told its agent id and the
/// instance.
pub(super) fn pane_identity(mux: &Mux, agent: &str) -> BTreeMap<String, String> {
    match mux.told_instance() {
        None => BTreeMap::new(),
        Some(instance) => BTreeMap::from([
            ("AGENT_FLEET_AGENT".to_string(), agent.to_string()),
            ("AGENT_FLEET_INSTANCE".to_string(), instance.to_string()),
        ]),
    }
}

/// One POSIX-shell export line for a profile's `env`, values quoted after tilde expansion.
pub(crate) fn env_export_line(env: &BTreeMap<String, String>, home: &Path) -> String {
    env.iter()
        .map(|(name, value)| {
            format!(
                "{name}={}",
                crate::cmdline::sh_quote(&expand_tilde(value, home))
            )
        })
        .fold("export".to_string(), |line, assignment| {
            format!("{line} {assignment}")
        })
}

/// Puts `bin` first on the pane's `PATH`.
pub(super) fn path_first_line(bin: &Path) -> String {
    let bin = crate::cmdline::sh_quote(&bin.to_string_lossy());
    format!("export PATH={bin}:\"$PATH\"")
}

/// Have the kernel take the agent in `pane` before the fleet itself when memory runs out, and
/// the agent's commands before its program (#2216). What the pane's shell starts afterwards
/// inherits it, so call this before the program starts. Nothing where the system has no such
/// number. It limits nothing: it only says who goes first.
pub(super) async fn goes_first(
    sock: &Mux,
    pane: &str,
    agent: &str,
    program: Option<&Program>,
    data_dir: &Path,
) -> Result<()> {
    let Some(score) = crate::platform::FACTS.oom_score else {
        return Ok(());
    };
    let env = match program.and_then(|p| p.start.command_env) {
        Some(var) => Some((var, command_env_file(data_dir, score)?)),
        None => None,
    };
    let (line, guard) = goes_first_line(score, env.as_ref().map(|(var, f)| (*var, f.as_path())));
    pane_run_confirmed(sock, pane, agent, "out-of-memory order", &line, &guard).await
}

/// The pane's line for [`goes_first`], and the guard that it took. `env` is the program's
/// variable and the file it is to name.
fn goes_first_line(score: &str, env: Option<(&str, &Path)>) -> (String, String) {
    // `>|`: a shell with `noclobber` set refuses `>` on a file that is there.
    let mut line = format!("echo {AGENT_SCORE} >| \"{score}\"");
    if let Some((var, file)) = env {
        let file = crate::cmdline::sh_quote(&file.to_string_lossy());
        // A file of the person's own stays; their agent's commands then rank as its program.
        line += &format!(" && {{ [ -n \"${var}\" ] || export {var}={file}; }}");
    }
    let guard = output_guard(&format!("/bin/cat {score}"), &format!("{AGENT_SCORE}\n"));
    (line, guard)
}

/// Write the file of [`COMMAND_ENV`] and say where it is. One for every agent of this host,
/// rewritten in place, so there is nothing to remove later.
fn command_env_file(data_dir: &Path, score: &str) -> Result<std::path::PathBuf> {
    let file = data_dir.join(COMMAND_ENV);
    // A name of its own: two spawns at once would else take each other's file.
    let tmp = file.with_extension(format!("{}.tmp", ulid::Ulid::new()));
    let text = format!("{{ echo {COMMAND_SCORE} >| \"{score}\"; }} 2>/dev/null || :\n");
    std::fs::write(&tmp, text)
        .and_then(|()| std::fs::rename(&tmp, &file))
        .with_context(|| format!("write {}", file.display()))?;
    Ok(file)
}

/// Arithmetic guard proving the pane's shell would start `file` for `name`: an alias, a function
/// or another `PATH` entry in front of it fails the guard.
pub(super) fn resolves_guard(name: &str, file: &Path) -> String {
    output_guard(
        &format!("command -v {name}"),
        &format!("{}\n", file.display()),
    )
}

/// Compares what `command` prints, as hex, with `said`; see [`env_arithmetic_guard`].
fn output_guard(command: &str, said: &str) -> String {
    let expr = crate::platform::FACTS.expr;
    let bytes = format!("x:{said}y");
    let expected = format!(
        "h{}",
        bytes
            .bytes()
            .map(|b| format!("{b:02x}"))
            .collect::<String>()
    );
    let probe = format!(
        "printf h; {{ printf x:; {command}; printf y; }} | /usr/bin/od -An -v -tx1 | /usr/bin/tr -d ' \\n'"
    );
    let g = format!(" + 0/$({expr} \"$({probe})\" = {expected})");
    format!("{g}{g}")
}

/// Arithmetic guards proving each exported variable is visible to a child process at its exact
/// value. `printenv` is that child process: it sees only exported variables, without a shell
/// rewriting shell-special names first. Its output is wrapped in `x:` and `y` sentinels (the final
/// `y` keeps every newline of the value intact) and compared as `h` plus lowercase hex: some
/// `expr` builds ignore whitespace in `=`, and the `h` keeps a numeric-looking hex string a
/// string. `expr` prints `1` only when the output is exact and `0` otherwise. The comparison runs inside the arithmetic expansion itself: a terminal
/// reply can split the print off the export, but cannot make the print skip it.
pub(super) fn env_arithmetic_guard(env: &BTreeMap<String, String>, home: &Path) -> String {
    env.iter()
        .map(|(name, value)| {
            let said = format!("{}\n", expand_tilde(value, home));
            output_guard(&format!("/usr/bin/printenv {name}"), &said)
        })
        .collect()
}

/// Refuses a profile's `env_file` the pane must not be given: a file that is missing, not a
/// regular file, open to other users, or holding no one-line value. An error names the variable
/// and the path as configured, never anything read from the file.
pub(super) fn check_env_files(env_file: &BTreeMap<String, String>, home: &Path) -> Result<()> {
    for (name, path) in env_file {
        crate::fleet_config::read_env_file(name, path, home)?;
    }
    Ok(())
}

/// The line that exports each `env_file` variable. The pane's shell reads the file itself, so the
/// typed line, and so the screen and the shell's history, hold the path alone; `export` is a
/// builtin, so no process is started with the value in its arguments. Tracing is switched off
/// first: it would print the value.
pub(super) fn env_file_line(env_file: &BTreeMap<String, String>, home: &Path) -> String {
    let exports: Vec<String> = env_file
        .iter()
        .map(|(name, path)| {
            let path = crate::cmdline::sh_quote(&expand_tilde(path, home));
            format!("{name}=\"$(/bin/cat {path})\" && export {name}")
        })
        .collect();
    format!("set +x +v; {}", exports.join(" && "))
}

/// Arithmetic guards proving a child process sees each `env_file` variable with its file's value.
/// Unlike [`env_arithmetic_guard`] no form of the value is typed: the shell compares the two
/// itself, with the builtin `test`.
pub(super) fn env_file_guard(env_file: &BTreeMap<String, String>, home: &Path) -> String {
    env_file
        .iter()
        .flat_map(|(name, path)| {
            let path = crate::cmdline::sh_quote(&expand_tilde(path, home));
            let child = format!("\"$(/usr/bin/printenv {name})\"");
            let g = format!(
                " + 0/$(test -n {child} && test {child} = \"$(/bin/cat {path})\" && echo 1 || echo 0)"
            );
            [g.clone(), g]
        })
        .collect()
}

/// `agent.start` retries on `agent_pane_busy`: a fresh pane's shell needs a moment first.
const BUSY_TRIES: u32 = 10;
const BUSY_WAIT: Duration = Duration::from_secs(2);
const READY_PROBES: u32 = 30;
const READY_WAIT: Duration = Duration::from_secs(60);
const INPUT_SETTLE: Duration = Duration::from_millis(250);
const INPUT_RETRY_WAIT: Duration = Duration::from_millis(100);
const CONFIRM_TRIES: u32 = 5;
/// The brief is sent only once an agent that never went `working` is re-sent to.
const STARTED: [&str; 3] = ["working", "blocked", "done"];

/// `line` typed into the pane's shell as one input submission. One submission keeps a terminal
/// control reply from landing between the text and Enter. The caller retries: permanent herdr
/// API errors must not hide inside a retry loop here.
async fn pane_input(sock: &Mux, pane: &str, line: &str) -> Result<()> {
    herdr_call(
        sock,
        "pane.send_input",
        json!({ "pane_id": pane, "text": line, "keys": ["enter"] }),
    )
    .await
    .map(|_| ())
}

/// #799: herdr typed the agent's command and a loaded pane lost the head of the bracketed-paste
/// end, so the shell got the command with a stray `~` on its end (`claude … --flag~`). True when
/// a screen line mentions `kind` and ends in `~`; the start is then cleared and made once more.
pub(super) fn mangled_start(kind: &str, screen: &str) -> bool {
    screen
        .lines()
        .map(str::trim_end)
        .any(|l| l.ends_with('~') && l.contains(kind))
}

/// An error a retry cannot fix: the pane or method is gone, or herdr rejected the request shape.
fn permanent_pane_error(e: &anyhow::Error) -> bool {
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

async fn pane_ctrl_c(sock: &Mux, pane: &str) -> Result<()> {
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
pub(super) async fn pane_ctrl_c_retried(sock: &Mux, pane: &str) -> Result<()> {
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

async fn pane_wait_marker(sock: &Mux, pane: &str, marker: &str) -> Result<()> {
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
fn arithmetic_confirmation(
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

fn readiness_probe(agent: &str, attempt: u32) -> (String, String) {
    arithmetic_confirmation(agent, "ready", attempt, "")
}

fn confirmed_line(
    agent: &str,
    use_: &str,
    attempt: u32,
    setup: &str,
    arithmetic_guard: &str,
) -> (String, String) {
    let (marker, print) = arithmetic_confirmation(agent, use_, attempt, arithmetic_guard);
    let line = if setup.is_empty() {
        print
    } else {
        format!("{setup} && {print}")
    };
    (marker, line)
}

/// Wait until the pane's shell has executed one complete disposable probe, then let it consume
/// whatever startup input was already queued and ctrl-c the resulting partial line. No ctrl-c is
/// sent before that first success: a shell still running its startup files may be slow, and
/// interrupting startup can remove the very PATH/environment setup the agent needs. The ctrl-c's
/// result is checked, and the next real line is submitted immediately after it — a sleep here
/// would only widen the race for a late terminal reply to land between cleanup and use.
pub(super) async fn pane_ready(sock: &Mux, pane: &str, agent: &str) -> Result<()> {
    let deadline = tokio::time::Instant::now() + READY_WAIT;
    let mut err = anyhow!("pane readiness probe never ran");
    for attempt in 0..READY_PROBES {
        if tokio::time::Instant::now() >= deadline {
            break;
        }
        let (marker, probe) = readiness_probe(agent, attempt);
        match pane_input(sock, pane, &probe).await {
            Err(e) if permanent_pane_error(&e) => {
                return Err(e.context("readiness probe rejected permanently"));
            }
            Err(e) => {
                err = e;
                tokio::time::sleep(INPUT_RETRY_WAIT).await;
                continue;
            }
            Ok(()) => {}
        }
        match pane_wait_marker(sock, pane, &marker).await {
            Ok(()) => {
                tokio::time::sleep(INPUT_SETTLE).await;
                pane_ctrl_c_retried(sock, pane)
                    .await
                    .context("ctrl-c after the readiness probe")?;
                return Ok(());
            }
            Err(e) if permanent_pane_error(&e) => {
                return Err(e.context("readiness wait rejected permanently"));
            }
            Err(e) => err = e,
        }
    }
    Err(err.context("the pane's shell never answered the readiness probe"))
}

/// Run one shell setup line and require its own arithmetic confirmation before believing it.
/// `unset_env` is security-relevant: herdr accepting the bytes is not enough, because a late
/// terminal-control reply can still corrupt or consume the line after readiness. On a timeout the
/// whole line is cleared and retried. `env` is correctness-relevant the same way. The caller's
/// operations are idempotent, so a partial or
/// corrupted attempt is corrected by a later one; the confirmation defines what must be true.
pub(super) async fn pane_run_confirmed(
    sock: &Mux,
    pane: &str,
    agent: &str,
    use_: &str,
    setup: &str,
    arithmetic_guard: &str,
) -> Result<()> {
    let mut err = anyhow!("confirmed shell setup never ran");
    for attempt in 0..CONFIRM_TRIES {
        if attempt > 0 {
            pane_ctrl_c_retried(sock, pane)
                .await
                .context("ctrl-c before shell setup retry")?;
        }
        let (marker, line) = confirmed_line(agent, use_, attempt, setup, arithmetic_guard);
        match pane_input(sock, pane, &line).await {
            Err(e) if permanent_pane_error(&e) => {
                return Err(e.context("shell setup rejected permanently"));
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
                return Err(e.context("shell setup confirmation rejected permanently"));
            }
            Err(e) => err = e,
        }
    }
    Err(err.context(format!("the pane's shell never confirmed {use_}")))
}

pub(super) async fn agent_start(host: &Host, name: &str, prof: &Profile, pane: &str) -> Result<()> {
    let mut err = anyhow!("agent.start never ran");
    for _ in 0..BUSY_TRIES {
        match herdr_call(
            &host.cfg.mux,
            "agent.start",
            json!({
                "name": name,
                "kind": prof.kind,
                "pane_id": pane,
                "args": prof.args,
                "timeout_ms": 120_000,
            }),
        )
        .await
        {
            Ok(_) => return Ok(()),
            Err(e) => {
                err = e;
                if !format!("{err:#}").contains("agent_pane_busy") {
                    return Err(err.context("agent.start"));
                }
                tokio::time::sleep(BUSY_WAIT).await;
            }
        }
    }
    Err(err.context("agent.start"))
}

/// #649's `Brief`: the delivery state of the spawn brief, the one value that says where
/// in the send it sits. Terminal states are `Taken`, `Blocked`, `NeverTook`, `RunFailed` — `Waiting`,
/// `Prompted`, `Nudged` only pass through. The table:
///   Waiting  → the agent rests at its prompt → Prompted{1}
///   Prompted → prompt answered working|blocked|done → Taken ; stalled → Nudged ;
///              a second stall → NeverTook
///   Nudged   → Enter shipped a paste sitting in the box; working|blocked in 15 s → Taken ;
///              else → Prompted{n+1}, but only while the composer still shows
///   any      → a blocking startup screen → Blocked
/// Refused: a third prompt; a prompt or a key while a blocking screen shows.
#[derive(Debug, PartialEq)]
pub(super) enum Brief {
    /// Sitting for the agent's prompt before the first send.
    Waiting,
    /// The brief was sent; `n` is the send attempt (1 or 2 — a third is refused).
    Prompted { n: u8 },
    /// One Enter is shipping a paste the prompt left in the box.
    Nudged { n: u8 },
    /// The agent went working|blocked|done after send `n`: the brief landed.
    Taken { n: u8 },
    /// A blocking startup screen holds the agent; the brief was never sent.
    Blocked { cause: &'static str },
    /// Two sends and a nudge, or the composer vanished: the brief never took.
    NeverTook,
    /// The brief was sent and the run it started failed: the multiplexer's own reason.
    RunFailed { why: String },
}

/// The brief, as the scripts learned to send it: wait for the agent at its prompt (`idle`, or
/// `done`: herdr 0.9.5 reports codex 0.172's fresh home screen as `done`, never `idle`, #305),
/// prompt with a wait for working|blocked|done; a stall gets one Enter — it ships a paste sitting
/// in the box — and only an agent still not working or blocked gets one re-send (`done` is where
/// it rested before the brief, so it proves nothing). A brief never lands twice.
pub(super) async fn brief_send(
    host: &Host,
    r: &SpawnRequested,
    brief: &str,
    kind: &str,
    pane: &str,
) -> Result<Brief> {
    let sock = &host.cfg.mux;
    let wait = |until: &[&str], ms: u64| {
        herdr_call(
            sock,
            "agent.wait",
            json!({ "target": r.name, "until": until, "timeout_ms": ms }),
        )
    };
    let prompt = |ms: u64| {
        herdr_call(
            sock,
            "agent.prompt",
            json!({
                "target": r.name,
                "text": brief,
                "wait": { "until": STARTED, "timeout_ms": ms },
            }),
        )
    };
    // Such a program (claude) gets no key until its own input box shows (#487): not a known dialog's absence,
    // which a new wording defeats, but the ready prompt's presence. Checked before every key.
    let gate = before_brief(kind);
    let needs_box = gate == BeforeBrief::InputBox;
    // No screen, no dialog, no key: the agent rests at idle or done, and the brief goes once.
    if !sock.has_shell() {
        wait(&["idle", "done"], 120_000)
            .await
            .context("the agent never went idle or done")?;
        let send = json!({ "target": r.name, "text": brief });
        if herdr_call(sock, "agent.prompt", send).await.is_err() {
            return Ok(Brief::NeverTook);
        }
        return Ok(match sock.first_run(&r.name).await? {
            FirstRun::Started => Brief::Taken { n: 1 },
            FirstRun::Never => Brief::NeverTook,
            FirstRun::Failed(why) => Brief::RunFailed { why },
        });
    }
    let mut state = Brief::Waiting;
    loop {
        match state {
            Brief::Waiting => {
                wait(&["idle", "done"], 120_000)
                    .await
                    .context("the agent never went idle or done")?;
                // A blocking startup screen takes keys as answers: the brief must never land
                // on it, so a screen that cannot be read is no go either.
                if gate == BeforeBrief::NoBlockingScreen {
                    let screen = screen_text(sock, pane)
                        .await
                        .context("cannot read the screen before the brief")?;
                    if let Some(cause) = blocking_screen(Some(kind), &screen) {
                        state = Brief::Blocked { cause };
                        continue;
                    }
                }
                state = Brief::Prompted { n: 1 };
            }
            Brief::Prompted { n } => {
                if needs_box {
                    input_box_wait(sock, pane, kind).await?;
                }
                if prompt(30_000).await.is_ok() {
                    state = Brief::Taken { n };
                } else if n == 1 {
                    state = Brief::Nudged { n };
                } else {
                    state = Brief::NeverTook;
                }
            }
            Brief::Nudged { n } => {
                // The Enter is a key like the brief: a dialog that came up after the stalled
                // send would take it as an answer, so the screen is read before it too (#489).
                if needs_box {
                    input_box_wait(sock, pane, kind).await?;
                } else {
                    let screen = screen_text(sock, pane)
                        .await
                        .context("cannot read the screen before the Enter")?;
                    if let Some(cause) = blocking_screen(Some(kind), &screen) {
                        state = Brief::Blocked { cause };
                        continue;
                    }
                }
                let _ = herdr_call(
                    sock,
                    "agent.send_keys",
                    json!({ "target": r.name, "keys": ["enter"] }),
                )
                .await;
                if wait(&["working", "blocked"], 15_000).await.is_ok() {
                    state = Brief::Taken { n };
                    continue;
                }
                // The re-send is refused unless the composer still shows — our text sitting
                // in it or the box empty. A brief whose status only lags (the first send did
                // land, working came late) must never be delivered a second time.
                let screen = screen_text(sock, pane)
                    .await
                    .context("cannot read the screen before the re-send")?;
                let takes_more = input_box_shows(kind, &screen);
                if let Some(cause) = blocking_screen(Some(kind), &screen) {
                    state = Brief::Blocked { cause };
                } else if !takes_more {
                    state = Brief::NeverTook;
                } else {
                    state = Brief::Prompted { n: n + 1 };
                }
            }
            Brief::Taken { .. }
            | Brief::Blocked { .. }
            | Brief::NeverTook
            | Brief::RunFailed { .. } => {
                return Ok(state);
            }
        }
    }
}

/// The last non-blank lines of the pane's visible screen: a brief that never lands names its own
/// cause (a dialog, a login, a crash) in `spawn.result`.
/// At most `LINES` lines and `BYTES` bytes (its end kept), so the failure's 4 KiB `tail` still
/// holds the cause in front of it: a 200-column rule of `─` is 600 bytes.
pub(super) async fn screen_tail(sock: &Mux, pane: &str) -> String {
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
pub(super) async fn screen_text(sock: &Mux, pane: &str) -> Result<String> {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_gone_orca_terminal_is_a_permanent_pane_error() {
        let e = anyhow::anyhow!("orca terminal send: terminal_not_found: no such terminal");
        assert!(permanent_pane_error(&e));
        assert!(!permanent_pane_error(&anyhow::anyhow!(
            "orca terminal send: runtime_unavailable: x"
        )));
    }

    #[test]
    fn an_orca_pane_is_told_its_agent_and_instance_and_a_herdr_pane_nothing() {
        assert!(pane_identity(&Mux::herdr("/s"), "agent:h/s/w-1").is_empty());
        let orca = Mux::orca("orca", "inst");
        assert_eq!(
            pane_identity(&orca, "agent:h/s/w-1"),
            BTreeMap::from([
                ("AGENT_FLEET_AGENT".to_string(), "agent:h/s/w-1".to_string()),
                ("AGENT_FLEET_INSTANCE".to_string(), "inst".to_string()),
            ])
        );
        // A tmux pane has no HERDR_* env either.
        let tmux =
            crate::mux::for_host(crate::fleet_config::MuxKind::Tmux, None, "inst", "s", None)
                .unwrap();
        assert_eq!(
            pane_identity(&tmux, "agent:h/s/w-1"),
            pane_identity(&orca, "agent:h/s/w-1")
        );
    }

    #[test]
    fn the_readiness_probe_never_echoes_its_own_marker() {
        let (marker, line) = readiness_probe("dv-7", 0);
        assert!(!line.contains(&marker), "{line}");
        assert!(line.contains("printf"), "{line}");
        assert_ne!(readiness_probe("dv-7", 1).0, marker);

        let out = std::process::Command::new("sh")
            .arg("-c")
            .arg(&line)
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
        assert_eq!(String::from_utf8(out.stdout).unwrap().trim(), marker);

        // Losing the arithmetic operator fuses two much longer decimal operands; unlike adjacent
        // quoted marker halves, that cannot expand back to the short confirmation number.
        let fused = line.replace(" + ", "");
        let out = std::process::Command::new("sh")
            .arg("-c")
            .arg(&fused)
            .output()
            .unwrap();
        assert_ne!(
            String::from_utf8(out.stdout).unwrap().trim(),
            marker,
            "{fused}"
        );
    }

    /// The typed line in a real shell: the shell and what it starts go first, and the file the
    /// program sources before a command puts that command further ahead.
    #[test]
    fn a_pane_and_what_it_starts_go_first_and_its_commands_before_them() {
        let Some(score) = crate::platform::FACTS.oom_score else {
            return;
        };
        let dir = tempfile::tempdir().unwrap();
        let env = command_env_file(dir.path(), score).unwrap();
        let (setup, guard) = goes_first_line(score, Some(("COMMANDS", &env)));
        let (marker, line) = confirmed_line("s-7", "order", 0, &setup, &guard);
        let child = format!("/bin/sh -c '/bin/cat {score}'");
        let script = format!("{line}; {child}; . \"$COMMANDS\"; {child}");
        let run = |own: Option<&str>| {
            let mut cmd = std::process::Command::new("sh");
            // `-C` is `noclobber`, which a person's shell may have set.
            cmd.args(["-C", "-c"]).arg(&script).env_remove("COMMANDS");
            if let Some(own) = own {
                cmd.env("COMMANDS", own);
            }
            String::from_utf8(cmd.output().unwrap().stdout).unwrap()
        };
        assert_eq!(run(None), format!("{marker}\n500\n800\n"));
        // A person's own file is kept, so their agent's commands stay where the agent is.
        assert_eq!(run(Some("/dev/null")), format!("{marker}\n500\n500\n"));
    }

    #[test]
    fn the_env_confirmation_expands_only_while_the_scrubbed_variables_are_unset() {
        let guard = " ${SCRUB_ME+/0} ${SCRUB_ME+/0}";
        let (marker, print) = arithmetic_confirmation("s-7", "env scrub", 0, guard);
        assert!(!print.contains(&marker), "{print}");
        assert_eq!(print.matches("${SCRUB_ME+/0}").count(), 2, "{print}");

        let run = |set: bool| {
            let mut cmd = std::process::Command::new("sh");
            cmd.arg("-c").arg(&print).env_remove("SCRUB_ME");
            if set {
                cmd.env("SCRUB_ME", "x");
            }
            cmd.output().unwrap()
        };
        let unset = run(false);
        assert!(unset.status.success(), "{unset:?}");
        assert_eq!(String::from_utf8(unset.stdout).unwrap().trim(), marker);
        let set = run(true);
        assert_ne!(String::from_utf8(set.stdout).unwrap().trim(), marker);
    }

    #[test]
    fn the_env_guard_tells_values_apart_that_differ_only_in_whitespace() {
        let vars: BTreeMap<String, String> =
            [("NL", "line\n"), ("PAD", " lead trail "), ("DBL", "a  b")]
                .into_iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect();
        let home = Path::new("/home/x");
        let line = env_export_line(&vars, home);
        let guard = env_arithmetic_guard(&vars, home);
        let (marker, print) = arithmetic_confirmation("s-7", "env export", 0, &guard);
        let run = |setup: &str| {
            let out = std::process::Command::new("sh")
                .arg("-c")
                .arg(format!("{setup}; {print}"))
                .output()
                .unwrap();
            String::from_utf8(out.stdout).unwrap().trim().to_string()
        };
        assert_eq!(run(&line), marker);
        for (name, value, altered) in [
            ("NL", "line\n", "line"),
            ("PAD", " lead trail ", "lead trail"),
            ("DBL", "a  b", "a b"),
        ] {
            let was = format!("{name}={}", crate::cmdline::sh_quote(value));
            let now = format!("{name}={}", crate::cmdline::sh_quote(altered));
            let wrong = line.replacen(&was, &now, 1);
            assert_ne!(wrong, line, "{name} was not altered");
            assert_ne!(run(&wrong), marker, "{name}: a whitespace change must fail");
        }
    }

    #[test]
    fn a_profile_env_line_quotes_values_expands_home_and_confirms_the_names_set() {
        let vars = [
            ("PLAIN".to_string(), "one".to_string()),
            ("SPACED".to_string(), "two words' worth".to_string()),
            ("CONFIG".to_string(), "~/cfg-root".to_string()),
            ("GLOB".to_string(), "a*?[x]".to_string()),
            ("INJECT".to_string(), "a;b$(x)`y`".to_string()),
            ("EMPTY".to_string(), String::new()),
        ]
        .into_iter()
        .collect();
        let home = Path::new("/home/x");
        let line = env_export_line(&vars, home);
        assert!(line.starts_with("export "), "{line}");
        assert!(line.contains("CONFIG=/home/x/cfg-root"), "{line}");
        assert!(line.contains("PLAIN=one"), "{line}");
        assert!(line.contains("SPACED='two words'\\'' worth'"), "{line}");
        assert_eq!(
            crate::cmdline::sh_quote("=printf"),
            "'=printf'",
            "zsh expands an unquoted leading equals as a command path"
        );
        let out = std::process::Command::new("sh")
            .arg("-c")
            .arg(format!(
                "{line}; printf '%s|%s|%s|%s|%s|%s' \"$CONFIG\" \"$PLAIN\" \"$SPACED\" \"$GLOB\" \"$INJECT\" \"$EMPTY\""
            ))
            .output()
            .unwrap();
        assert_eq!(
            String::from_utf8(out.stdout).unwrap(),
            "/home/x/cfg-root|one|two words' worth|a*?[x]|a;b$(x)`y`|"
        );

        let guard = env_arithmetic_guard(&vars, home);
        for var in ["CONFIG", "EMPTY", "GLOB", "INJECT", "PLAIN", "SPACED"] {
            assert_eq!(
                guard.matches(&format!("/usr/bin/printenv {var}")).count(),
                2,
                "{guard}"
            );
        }
        assert!(guard.contains("h783a74776f"), "{guard}");
        assert!(
            guard.contains("| /usr/bin/od ") && guard.contains("| /usr/bin/tr "),
            "{guard}"
        );
        let (marker, print) = arithmetic_confirmation("s-7", "env export", 0, &guard);
        let run = |setup: &str| {
            std::process::Command::new("sh")
                .arg("-c")
                .arg(format!("{setup}; {print}"))
                .output()
                .unwrap()
        };
        assert_eq!(String::from_utf8(run(&line).stdout).unwrap().trim(), marker);
        let quoted = crate::cmdline::sh_quote("two words' worth");
        let wrong = line.replacen(&format!("SPACED={quoted}"), "SPACED=wrong", 1);
        assert_ne!(wrong, line, "the export assignment alone was corrupted");
        assert_ne!(
            String::from_utf8(run(&wrong).stdout).unwrap().trim(),
            marker,
            "an inherited or corrupted value cannot satisfy the exact-value confirmation"
        );
        let missing_empty = line.replacen(" EMPTY=''", "", 1);
        assert_ne!(missing_empty, line);
        assert_ne!(
            String::from_utf8(run(&missing_empty).stdout)
                .unwrap()
                .trim(),
            marker,
            "an unset variable is not an exported empty value"
        );
        let unexported = line.replacen("export ", "", 1);
        assert_ne!(
            unexported, line,
            "the export command itself was not corrupted"
        );
        assert_ne!(
            String::from_utf8(run(&unexported).stdout).unwrap().trim(),
            marker,
            "a shell variable without the export attribute cannot satisfy the confirmation"
        );
        let no_rhs = print.replace(" = ", " ");
        assert_ne!(no_rhs, print, "the comparison itself was not corrupted");
        let corrupted_print = std::process::Command::new("sh")
            .arg("-c")
            .arg(format!("{line}; {no_rhs}"))
            .output()
            .unwrap();
        assert_ne!(
            String::from_utf8(corrupted_print.stdout).unwrap().trim(),
            marker,
            "a corrupted comparison cannot confirm the export"
        );
    }

    /// A file holding `text` at `mode`, and the `env_file` that names it.
    fn key_file(dir: &Path, text: &str, mode: u32) -> BTreeMap<String, String> {
        use std::os::unix::fs::PermissionsExt as _;
        let path = dir.join("it's a key");
        let _ = std::fs::remove_file(&path);
        std::fs::write(&path, text).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode)).unwrap();
        BTreeMap::from([("KEY".to_string(), path.to_str().unwrap().to_string())])
    }

    #[test]
    fn a_key_file_line_exports_the_value_and_never_types_it() {
        let dir = tempfile::tempdir().unwrap();
        let key = "invented-key $(x) 'q'";
        let vars = key_file(dir.path(), &format!("{key}\n"), 0o600);
        let home = Path::new("/home/x");
        let line = env_file_line(&vars, home);
        let guard = env_file_guard(&vars, home);
        let (marker, typed) = confirmed_line("s-7", "key file export", 0, &line, &guard);
        let hex: String = key.bytes().map(|b| format!("{b:02x}")).collect();
        assert!(
            !typed.contains("invented") && !typed.contains(&hex),
            "{typed}"
        );

        let (_, print) = arithmetic_confirmation("s-7", "key file export", 0, &guard);
        for shell in ["sh", "bash", "zsh"] {
            let run = |script: String| {
                std::process::Command::new(shell)
                    .arg("-c")
                    .arg(script)
                    .env_remove("KEY")
                    .output()
            };
            // Not every machine has every shell.
            let Ok(out) = run(format!("set -x; {typed}; /usr/bin/printenv KEY")) else {
                continue;
            };
            assert_eq!(
                String::from_utf8(out.stdout).unwrap(),
                format!("{marker}\n{key}\n"),
                "{shell}"
            );
            assert!(
                !String::from_utf8_lossy(&out.stderr).contains("invented"),
                "{shell}: tracing printed the value"
            );
            for (broken, why) in [
                (line.replacen("export KEY", "true", 1), "not exported"),
                (format!("{line}; export KEY=other"), "another value"),
                (String::new(), "never read"),
            ] {
                let out = run(format!("{broken}; {print}")).unwrap();
                assert!(
                    !String::from_utf8(out.stdout).unwrap().contains(&marker),
                    "{shell}: {why}"
                );
            }
        }
    }

    #[test]
    fn a_key_file_that_is_missing_empty_open_or_no_one_line_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let check = |vars: &BTreeMap<String, String>| {
            check_env_files(vars, dir.path()).map_err(|e| format!("{e:#}"))
        };
        for text in ["invented", "invented\n"] {
            check(&key_file(dir.path(), text, 0o600)).unwrap();
        }
        check(&key_file(dir.path(), "invented", 0o400)).unwrap();
        for (text, mode, why) in [
            ("", 0o600, "is empty"),
            ("\n\n", 0o600, "is empty"),
            ("invented", 0o640, "open to other users (mode 640)"),
            ("invented", 0o604, "open to other users"),
            ("invented\r\n", 0o600, "control character"),
            ("invented\nsecond", 0o600, "more than one line"),
        ] {
            let e = check(&key_file(dir.path(), text, mode)).unwrap_err();
            assert!(e.contains(why) && e.contains("env_file KEY: "), "{e}");
            assert!(!e.contains("invented") && !e.contains("second"), "{e}");
        }
        for (path, why) in [("~/absent", "No such file"), ("~", "is not a file")] {
            let vars = BTreeMap::from([("KEY".to_string(), path.to_string())]);
            let e = check(&vars).unwrap_err();
            assert!(e.contains(why), "{e}");
        }
    }

    /// #799: a typed agent command with a stray `~` is a mangled start; a clean screen is not.
    #[test]
    fn a_command_line_ending_in_a_tilde_is_a_mangled_start() {
        let bad = "➜ claude --model haiku --dangerously-skip-permissions~\nerror: unknown option '--dangerously-skip-permissions~'\n";
        assert!(mangled_start("claude", bad));
        assert!(mangled_start(
            "codex",
            "➜ codex -c check_for_update_on_startup=false~  \n"
        ));
        assert!(!mangled_start("claude", "➜ claude --model haiku\n"));
        assert!(!mangled_start("claude", "~/work/repo\n"));
    }
}
