//! Google's Antigravity CLI.

use super::screen::{ProgramScreen, StateReader, USUAL, last_said, plain};
use super::{Compaction, Program};
use crate::event::{AgentState, StuckCause};

pub(super) const AGY: Program = Program {
    kind: "agy",
    process: "agy",
    offered: true,
    queues_input: false,
    compaction: Compaction::Before,
    cache_dir: None,
    ends_turn_with: Some(StuckCause::Quota),
    screen: ProgramScreen {
        blocking: None,
        state: StateReader::Plain(agy_screen),
        input_box,
        typed: Some(typed),
        box_closed: true,
        lines: &USUAL,
    },
};

/// Its box is a bare `>` row that stays drawn while it works, so the `esc to cancel` footer
/// refuses it; a `> text` line reads as its own submitted echo.
fn input_box(screen: &str) -> bool {
    !screen.contains("esc to cancel") && last_said(screen).iter().any(|l| l.trim() == ">")
}

/// What an agy screen says: its input box (`>` between two rules) with `esc to cancel` in the
/// footer under it is `Working`; an empty box is `Idle`. `None`: no box, or text typed in it.
/// agy's blocked screens are not read (none observed).
pub(crate) fn agy_screen(screen: &str) -> Option<AgentState> {
    let lines: Vec<&str> = screen.lines().collect();
    let rule = |l: &str| l.starts_with(&"─".repeat(10));
    let top = (1..lines.len().saturating_sub(1)).rev().find(|&i| {
        lines[i].trim_start().starts_with('>') && rule(lines[i - 1]) && rule(lines[i + 1])
    })?;
    if lines[top + 2..].iter().any(|l| l.contains("esc to cancel")) {
        Some(AgentState::Working)
    } else if lines[top].trim() == ">" {
        Some(AgentState::Idle)
    } else {
        None
    }
}

/// agy's box: `>` between two rules, empty or holding what was typed.
fn typed(ansi: &str) -> Option<bool> {
    let plain = plain(ansi);
    let lines: Vec<&str> = plain.lines().collect();
    let rule = |l: &str| l.starts_with(&"─".repeat(10));
    let at = (1..lines.len().saturating_sub(1)).rev().find(|&i| {
        lines[i].trim_start().starts_with('>') && rule(lines[i - 1]) && rule(lines[i + 1])
    })?;
    Some(lines[at].trim() != ">")
}
