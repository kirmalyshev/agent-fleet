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

/// Each line of an ANSI screen as its characters, `true` where one is dim or inverse: a
/// program's placeholder, suggestion or cursor, never typed text.
fn styled_lines(screen: &str) -> Vec<Vec<(char, bool)>> {
    let (mut dim, mut inverse) = (false, false);
    let mut lines = vec![Vec::new()];
    let mut chars = screen.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\u{1b}' => {
                if chars.next_if_eq(&'[').is_none() {
                    continue;
                }
                let mut params = String::new();
                let mut end = None;
                for c in chars.by_ref() {
                    if ('\u{40}'..='\u{7e}').contains(&c) {
                        end = Some(c);
                        break;
                    }
                    params.push(c);
                }
                if end != Some('m') {
                    continue;
                }
                let mut p = params.split(';').map(|v| v.parse::<u32>().unwrap_or(0));
                while let Some(v) = p.next() {
                    match v {
                        0 => (dim, inverse) = (false, false),
                        2 => dim = true,
                        22 => dim = false,
                        7 => inverse = true,
                        27 => inverse = false,
                        // An extended color's own numbers are no attributes.
                        38 | 48 => match p.next() {
                            Some(5) => drop(p.next()),
                            Some(2) => drop(p.nth(2)),
                            _ => {}
                        },
                        _ => {}
                    }
                }
            }
            '\n' => lines.push(Vec::new()),
            '\r' => {}
            c => lines
                .last_mut()
                .expect("one line at least")
                .push((c, dim || inverse)),
        }
    }
    lines
}

/// `screen` (ANSI) as plain text.
pub(crate) fn plain(screen: &str) -> String {
    let lines: Vec<String> = styled_lines(screen)
        .iter()
        .map(|l| l.iter().map(|(c, _)| *c).collect())
        .collect();
    lines.join("\n")
}

/// Whether `screen` (ANSI) shows typed, unsent text on `kind`'s prompt line. `None` when no
/// prompt line can be found.
pub fn draft(kind: &str, screen: &str) -> Option<bool> {
    let lines = styled_lines(screen);
    let plain: Vec<String> = lines
        .iter()
        .map(|l| l.iter().map(|(c, _)| *c).collect())
        .collect();
    let rule = |l: &String| {
        let t = l.trim();
        t.starts_with(&"─".repeat(10)) && t.ends_with('─')
    };
    let (glyphs, start): (&[char], usize) = match kind {
        // Claude's box: a rule, the prompt glyph, a rule below.
        "claude" => (
            &['❯', '>'],
            (1..plain.len()).rev().find(|&i| {
                rule(&plain[i - 1])
                    && plain[i].trim_start().starts_with(['❯', '>'])
                    && plain[i + 1..].iter().any(rule)
            })?,
        ),
        "codex" => (
            &['›'],
            plain
                .iter()
                .rposition(|l| l.trim_start().starts_with('›'))?,
        ),
        _ => return None,
    };
    let body = lines[start..]
        .iter()
        .zip(&plain[start..])
        .take_while(|(_, p)| match kind {
            "claude" => !rule(p),
            _ => !p.trim().is_empty(),
        });
    let mut glyph_seen = false;
    for (line, _) in body {
        for &(c, faint) in line {
            if !glyph_seen && glyphs.contains(&c) {
                glyph_seen = true;
            } else if !faint && !c.is_whitespace() {
                return Some(true);
            }
        }
    }
    Some(false)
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

    #[test]
    fn a_draft_is_typed_text_not_a_placeholder_suggestion_or_cursor() {
        let box_of = |line: &str| {
            format!(
                "out\r\n{r}\r\n{line}\r\n{r}\r\n  footer\r\n",
                r = "─".repeat(20)
            )
        };
        let claude = |line: &str| draft("claude", &box_of(line));
        assert_eq!(claude("❯\u{a0}"), Some(false));
        assert_eq!(
            claude("❯\u{a0}\x1b[0m\x1b[2mrun ./dev down\x1b[0m"),
            Some(false)
        );
        assert_eq!(
            claude("❯ \x1b[7mr\x1b[0m\x1b[2mun it\x1b[0m"),
            Some(false),
            "the cursor on a suggestion"
        );
        assert_eq!(claude("❯\u{a0}retire the other"), Some(true));
        // A color's numbers (38;2;…) are not the dim attribute.
        assert_eq!(
            claude("\x1b[38;2;168;168;168m❯ \x1b[38;2;255;255;255mhalf a thought"),
            Some(true)
        );
        assert_eq!(draft("claude", "❯ 1. Yes\n  2. No\n"), None);
        assert_eq!(
            draft("codex", "› \x1b[2mAsk anything\x1b[0m\n\n  x"),
            Some(false)
        );
        assert_eq!(draft("codex", "› fix it\n\n  x"), Some(true));
    }
}
