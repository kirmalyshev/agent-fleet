//! Driving a pane: shell input, ctrl-c, the readiness probe and the confirmed setup lines, the
//! agent start, the brief's send, and reading the screen.

use crate::first_turn::Watch;
use std::time::Duration;

use anyhow::{Context, Result, anyhow};
use serde_json::json;

use super::{Profile, blocking_screen, input_box_shows, input_box_wait};
use crate::event::*;
use crate::host::Host;
use crate::mux::{FirstRun, herdr_call};
pub(super) use crate::pane_setup::env_arithmetic_guard;
pub(crate) use crate::pane_setup::env_export_line;
pub(super) use crate::pane_setup::{
    Checked, ProfileEnv, check_env_files, goes_first, lower, pane_identity, pane_ready,
    pane_run_confirmed, profile_env,
};
#[cfg(test)]
pub(super) use crate::pane_setup::{env_file_guard, env_file_line};
#[cfg(test)]
pub(super) use crate::pane_shell::arithmetic_confirmation;
pub(super) use crate::pane_shell::{
    at_bare_shell, not_started, pane_interrupt, program_missing, screen_tail, screen_text,
    shell_alone, without_brief,
};
use crate::program::start::{BeforeBrief, before_brief};

/// `agent.start` retries on `agent_pane_busy`: a fresh pane's shell needs a moment first.
const BUSY_TRIES: u32 = 10;
const BUSY_WAIT: Duration = Duration::from_secs(2);
/// The brief is sent only once an agent that never went `working` is re-sent to.
const STARTED: [&str; 3] = ["working", "blocked", "done"];

/// #799: herdr typed the agent's command and a loaded pane lost the head of the bracketed-paste
/// end, so the shell got the command with a stray `~` on its end (`claude … --flag~`). True when
/// a screen line mentions `kind` and ends in `~`; the start is then cleared and made once more.
pub(super) fn mangled_start(kind: &str, screen: &str) -> bool {
    screen
        .lines()
        .map(str::trim_end)
        .any(|l| l.ends_with('~') && l.contains(kind))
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
/// in the send it sits. Terminal states are `Taken`, `Blocked`, `NeverTook`, `RunFailed`, `Ended`, `Unread` — `Waiting`,
/// `Prompted`, `Nudged` only pass through. The table:
///   Waiting  → the agent rests at its prompt → Prompted{1}
///   Prompted → prompt answered working|blocked|done → Taken ; stalled → Nudged ;
///              a second stall → NeverTook
///   Nudged   → Enter shipped a paste sitting in the box; working|blocked in 15 s → Taken ;
///              else → Prompted{n+1}, but only while the composer still shows
///   any      → a blocking startup screen → Blocked
///   Prompted, Nudged → right before the key the pane is at its bare shell → Ended ;
///              that cannot be told → Unread
/// Refused: a third prompt; a prompt or a key while a blocking screen shows, or unless the pane
/// is seen not to be at its bare shell (#3290).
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
    /// The program left the pane's shell alone before a send or the Enter; `typed` where the
    /// brief had gone out once.
    Ended { typed: bool },
    /// The pane's processes could not be read before a send or the Enter.
    Unread { typed: bool },
}

/// Why the next key must not be typed, asked of the pane's processes: `None` with a program
/// in front of the shell.
async fn no_key(host: &Host, pane: &str, typed: bool) -> Option<Brief> {
    match at_bare_shell(&host.cfg.mux, pane).await {
        Some(false) => None,
        Some(true) => Some(Brief::Ended { typed }),
        None => Some(Brief::Unread { typed }),
    }
}

/// How long a spawn waits for the turn of a first message before it leaves the start open, so
/// the host's other starts go on. A turn is usually proven within a second.
const OPEN_AFTER: Duration = Duration::from_millis(if cfg!(test) { 200 } else { 20_000 });

/// From the start: when whoever asked hears that no turn has been seen yet, and when the start
/// is given up and its pane closed.
pub(super) const SAY_AFTER: chrono::Duration = chrono::Duration::seconds(150);
pub(super) const GIVE_UP_AFTER: chrono::Duration = chrono::Duration::minutes(15);

/// The most starts a host leaves open at once; none is begun while it has this many.
pub(super) const MAX_OPEN: usize = 4;

/// A start whose program runs and has shown no turn yet. Every state but the first two is the
/// end: the request is answered on the move into it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) enum LeftOpen {
    /// Nothing said yet.
    Quiet,
    /// Whoever asked knows that no turn has been seen.
    Said,
    Taken,
    /// The program ended, or stands at the dialog named.
    Ended(Option<&'static str>),
    GivenUp,
    /// Given up with a pane nobody could look at: nothing of it is closed.
    Unseen,
}

/// What one look at an open start found.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) enum Look {
    TurnBegan,
    Gone,
    Dialog(&'static str),
    SayTime,
    TimeUp,
    /// The time is up, no proof, and the multiplexer did not answer about the pane.
    NoAnswer,
}

impl LeftOpen {
    /// The one table of moves. A pair it does not list is refused.
    pub(super) fn next(self, look: Look) -> Option<Self> {
        use LeftOpen as S;
        match (self, look) {
            (S::Quiet | S::Said, Look::TurnBegan) => Some(S::Taken),
            (S::Quiet | S::Said, Look::Gone) => Some(S::Ended(None)),
            (S::Quiet | S::Said, Look::Dialog(cause)) => Some(S::Ended(Some(cause))),
            (S::Quiet, Look::SayTime) => Some(S::Said),
            (S::Quiet | S::Said, Look::TimeUp) => Some(S::GivenUp),
            (S::Quiet | S::Said, Look::NoAnswer) => Some(S::Unseen),
            _ => None,
        }
    }
}

/// Did the turn of `r`'s first message begin (#3290)? Proof is the program's own report of the
/// prompt, the line in its session file, or the agent seen `working`: `done` and `idle` are
/// also what a program shows that never started one, and `blocked` what a dialog before any
/// turn shows.
pub(super) async fn turn_began(
    host: &Host,
    r: &SpawnRequested,
    kind: &str,
    since: chrono::DateTime<chrono::Utc>,
    session: Option<&Watch>,
) -> bool {
    if host.reported_prompt(&r.agent, kind, since) || session.is_some_and(|s| s.shows(since)) {
        return true;
    }
    let working = json!({ "target": r.name, "until": ["working"], "timeout_ms": 1_000 });
    herdr_call(&host.cfg.mux, "agent.wait", working)
        .await
        .is_ok()
}

/// Waits for [`turn_began`], typing nothing.
pub(super) async fn first_message_taken(
    host: &Host,
    r: &SpawnRequested,
    kind: &str,
    pane: &str,
    since: chrono::DateTime<chrono::Utc>,
    session: Option<&Watch>,
) -> Result<Brief> {
    let sock = &host.cfg.mux;
    let deadline = tokio::time::Instant::now() + OPEN_AFTER;
    let not_taken = loop {
        // Asked at every look: a session file holds the line within a second of the turn's start.
        if turn_began(host, r, kind, since, session).await {
            return Ok(Brief::Taken { n: 1 });
        }
        // A screen that cannot be read is read again: the agent may be at work behind it.
        let screen = screen_text(sock, pane).await;
        if let Ok(screen) = &screen
            && let Some(cause) = blocking_screen(Some(kind), screen)
        {
            break Ok(Brief::Blocked { cause });
        }
        if at_bare_shell(sock, pane).await == Some(true) {
            break Ok(Brief::Ended { typed: false });
        }
        if tokio::time::Instant::now() >= deadline {
            let read = screen.context("cannot read the screen after the start");
            break read.map(|_| Brief::NeverTook);
        }
        tokio::time::sleep(crate::pane_shell::INPUT_SETTLE).await;
    };
    // Every way out but `Taken` closes the pane, and a turn can begin between the question and
    // what was seen after it: asked once more.
    if turn_began(host, r, kind, since, session).await {
        return Ok(Brief::Taken { n: 1 });
    }
    not_taken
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
    crate::typed::note(&host.cfg.data_dir, brief);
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
                // In slices, so that a dialog the fleet knows is named at once, not when the
                // whole wait has run out.
                let mut slices = 12;
                let mut dialog = None;
                while let Err(e) = wait(&["idle", "done"], 10_000).await {
                    let shown = screen_text(sock, pane).await.unwrap_or_default();
                    dialog = blocking_screen(Some(kind), &shown);
                    slices -= 1;
                    if dialog.is_some() {
                        break;
                    }
                    if slices == 0 || !format!("{e:#}").contains("timeout") {
                        return Err(e.context("the agent never went idle or done"));
                    }
                }
                if let Some(cause) = dialog {
                    state = Brief::Blocked { cause };
                    continue;
                }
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
                // A program that has ended shows no box either. That first look decides: with
                // no box seen, no later one may let a key through (#487).
                if needs_box && let Err(e) = input_box_wait(sock, pane, kind).await {
                    if at_bare_shell(sock, pane).await != Some(true) {
                        return Err(e);
                    }
                    state = Brief::Ended { typed: n > 1 };
                    continue;
                }
                if let Some(stop) = no_key(host, pane, n > 1).await {
                    state = stop;
                } else if prompt(30_000).await.is_ok() {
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
                    if let Err(e) = input_box_wait(sock, pane, kind).await {
                        if at_bare_shell(sock, pane).await != Some(true) {
                            return Err(e);
                        }
                        state = Brief::Ended { typed: true };
                        continue;
                    }
                } else {
                    let screen = screen_text(sock, pane)
                        .await
                        .context("cannot read the screen before the Enter")?;
                    if let Some(cause) = blocking_screen(Some(kind), &screen) {
                        state = Brief::Blocked { cause };
                        continue;
                    }
                }
                if let Some(stop) = no_key(host, pane, true).await {
                    state = stop;
                    continue;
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
            | Brief::RunFailed { .. }
            | Brief::Ended { .. }
            | Brief::Unread { .. } => {
                return Ok(state);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    /// Every state with every look: nothing but these moves.
    #[test]
    fn the_open_start_table_lists_every_legal_move_and_no_other() {
        use super::{LeftOpen as S, Look as L};
        let states = [
            S::Quiet,
            S::Said,
            S::Taken,
            S::Ended(None),
            S::Ended(Some("trust")),
            S::GivenUp,
            S::Unseen,
        ];
        let looks = [
            L::TurnBegan,
            L::Gone,
            L::Dialog("trust"),
            L::SayTime,
            L::TimeUp,
            L::NoAnswer,
        ];
        let mut legal = vec![(S::Quiet, L::SayTime, S::Said)];
        for from in [S::Quiet, S::Said] {
            legal.extend([
                (from, L::TurnBegan, S::Taken),
                (from, L::Gone, S::Ended(None)),
                (from, L::Dialog("trust"), S::Ended(Some("trust"))),
                (from, L::TimeUp, S::GivenUp),
                (from, L::NoAnswer, S::Unseen),
            ]);
        }
        for from in states {
            for look in looks {
                let want = legal.iter().find(|(f, l, _)| *f == from && *l == look);
                assert_eq!(
                    from.next(look),
                    want.map(|(.., to)| *to),
                    "{from:?} {look:?}"
                );
            }
        }
    }

    use super::*;
    use crate::mux::Mux;
    use crate::pane_setup::*;
    use crate::pane_shell::permanent_pane_error;
    use std::collections::BTreeMap;
    use std::path::Path;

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
        let (marker, line) = readiness_probe("dv-7", "ready", 0);
        assert!(!line.contains(&marker), "{line}");
        assert!(line.contains("printf"), "{line}");
        assert_ne!(readiness_probe("dv-7", "ready", 1).0, marker);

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
        let env = crate::limits::command_env_file(dir.path(), score).unwrap();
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
