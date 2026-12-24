//! `agent-fleet restart`: the parts with no I/O. The progress of one restart as one state with
//! its transition table, the arguments a program is resumed with, and the unsent draft on a
//! prompt line. The host runs them (`host/restart.rs`).

use serde::{Deserialize, Serialize};

/// The longest a request waits for the agent's turn to end.
pub const IDLE_BOUND_MIN: u64 = 10;

/// Where one restart is, keyed by its `restart.requested`. Each request is a new object, so a
/// final phase is what refuses a late move.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "phase", rename_all = "snake_case")]
pub enum Phase {
    /// Waiting for the turn to end. Nothing was typed.
    Waiting,
    /// `/exit` sent.
    Exiting,
    /// The old program left; the pane is at its shell.
    AtShell,
    /// The resume was asked of the multiplexer.
    Starting,
    /// The program started; its identity is being proved.
    Proving,
    Restarted,
    /// The agent was left as it was.
    Refused {
        why: String,
    },
    /// The agent did not come back.
    Failed {
        why: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Move {
    Exit,
    Left,
    Start,
    Started,
    Proved,
    Refuse(String),
    Fail(String),
}

impl Phase {
    /// The transition table. `None` refuses the move.
    pub fn next(&self, m: &Move) -> Option<Phase> {
        use Phase as P;
        Some(match (self, m) {
            (P::Waiting, Move::Exit) => P::Exiting,
            (P::Exiting, Move::Left) => P::AtShell,
            (P::AtShell, Move::Start) => P::Starting,
            (P::Starting, Move::Started) => P::Proving,
            (P::Proving, Move::Proved) => P::Restarted,
            // Only while the old program is still in the pane.
            (P::Waiting | P::Exiting, Move::Refuse(why)) => P::Refused { why: why.clone() },
            (P::Exiting | P::AtShell | P::Starting | P::Proving, Move::Fail(why)) => {
                P::Failed { why: why.clone() }
            }
            _ => return None,
        })
    }

    /// Whether the pane is the restart's: nothing else types into it, and what it shows is no
    /// news of the agent.
    pub fn holds_pane(&self) -> bool {
        matches!(
            self,
            Self::Exiting | Self::AtShell | Self::Starting | Self::Proving
        )
    }

    pub fn is_final(&self) -> bool {
        matches!(
            self,
            Self::Restarted | Self::Refused { .. } | Self::Failed { .. }
        )
    }
}

fn base(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

/// The arguments `argv` (a running `kind`) was given, without its program. `None` when `argv`
/// is not that program.
pub fn program_args<'a>(kind: &str, argv: &'a [String]) -> Option<&'a [String]> {
    let first = argv.first()?;
    if base(first) == kind {
        return Some(&argv[1..]);
    }
    // An npm install runs as `node <path>/<kind>`.
    (base(first) == "node" && base(argv.get(1)?) == kind).then(|| &argv[2..])
}

/// The arguments that resume `session` with what `args` started: the old session choice and the
/// opening prompt go, everything else stays. `None` when `kind` cannot be resumed.
pub fn resume_args(kind: &str, session: &str, args: &[String]) -> Option<Vec<String>> {
    // Claude takes its opening after `--`; a hand start may put it first.
    let args = args.split(|a| a == "--").next().unwrap_or_default();
    let mut rest = args.iter().peekable();
    let mut out: Vec<String> = match kind {
        "claude" => vec!["--resume".into(), session.into()],
        "codex" => {
            if rest.next_if(|a| *a == "resume").is_some() {
                rest.next_if(|a| !a.starts_with('-') || *a == "--last");
            }
            vec!["resume".into(), session.into()]
        }
        _ => return None,
    };
    while rest.next_if(|a| !a.starts_with('-')).is_some() {}
    while let Some(a) = rest.next() {
        match a.as_str() {
            "--continue" | "--fork-session" => {}
            "-c" if kind == "claude" => {}
            "--resume" | "-r" | "--session-id" | "--from-pr" if kind == "claude" => {
                rest.next_if(|v| !v.starts_with('-'));
            }
            a if kind == "claude"
                && (a.starts_with("--resume=") || a.starts_with("--session-id=")) => {}
            _ => out.push(a.clone()),
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn phases() -> Vec<Phase> {
        use Phase as P;
        let why = || "w".to_string();
        vec![
            P::Waiting,
            P::Exiting,
            P::AtShell,
            P::Starting,
            P::Proving,
            P::Restarted,
            P::Refused { why: why() },
            P::Failed { why: why() },
        ]
    }

    #[test]
    fn the_restart_table_lists_every_legal_move_and_no_other() {
        use Phase as P;
        let why = || "w".to_string();
        let moves = [
            Move::Exit,
            Move::Left,
            Move::Start,
            Move::Started,
            Move::Proved,
            Move::Refuse(why()),
            Move::Fail(why()),
        ];
        let failed = P::Failed { why: why() };
        let refused = P::Refused { why: why() };
        let legal = [
            (P::Waiting, Move::Exit, P::Exiting),
            (P::Waiting, Move::Refuse(why()), refused.clone()),
            (P::Exiting, Move::Left, P::AtShell),
            (P::Exiting, Move::Refuse(why()), refused.clone()),
            (P::Exiting, Move::Fail(why()), failed.clone()),
            (P::AtShell, Move::Start, P::Starting),
            (P::AtShell, Move::Fail(why()), failed.clone()),
            (P::Starting, Move::Started, P::Proving),
            (P::Starting, Move::Fail(why()), failed.clone()),
            (P::Proving, Move::Proved, P::Restarted),
            (P::Proving, Move::Fail(why()), failed.clone()),
        ];
        for from in phases() {
            for m in &moves {
                let want = legal
                    .iter()
                    .find(|(f, l, _)| *f == from && l == m)
                    .map(|(.., to)| to.clone());
                assert_eq!(from.next(m), want, "{from:?} {m:?}");
            }
        }
    }

    fn args(a: &[&str]) -> Vec<String> {
        a.iter().map(|a| a.to_string()).collect()
    }

    #[test]
    fn a_resume_keeps_the_arguments_and_drops_the_old_session_and_opening() {
        let had = args(&[
            "--model",
            "opus",
            "--resume",
            "old",
            "--permission-mode",
            "auto",
            "--mcp-config",
            "a.json",
            "--",
            "Do the work",
        ]);
        assert_eq!(
            resume_args("claude", "s1", &had).unwrap(),
            args(&[
                "--resume",
                "s1",
                "--model",
                "opus",
                "--permission-mode",
                "auto",
                "--mcp-config",
                "a.json"
            ])
        );
        assert_eq!(
            resume_args("claude", "s1", &args(&["hello", "-c", "--resume=x"])).unwrap(),
            args(&["--resume", "s1"])
        );
        assert_eq!(
            resume_args("codex", "s1", &args(&["resume", "old", "-c", "a=b"])).unwrap(),
            args(&["resume", "s1", "-c", "a=b"])
        );
        assert_eq!(resume_args("devin", "s1", &[]), None);
        let node = args(&["node", "/x/bin/codex", "-m", "g"]);
        assert_eq!(program_args("codex", &node).unwrap(), args(&["-m", "g"]));
        assert_eq!(program_args("claude", &args(&["zsh"])), None);
    }
}
