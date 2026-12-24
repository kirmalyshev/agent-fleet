//! Devin's CLI.

use chrono::{DateTime, Duration, Utc};

use super::screen::{
    Lines, ProgramScreen, RL_DEFAULT, Screen, StateReader, alert_icon, last_said, notice_text,
    plain, retry_in,
};
use super::start::{BeforeBrief, Coordinator, Setup, Start};
use super::{Compaction, Offer, Program};
use crate::event::{AgentState, StuckCause};

pub(super) const DEVIN: Program = Program {
    kind: "devin",
    process: "devin",
    offered: Offer::Rules,
    queues_input: false,
    compaction: Compaction::After,
    cache_dir: Some("devin"),
    ends_turn_with: Some(StuckCause::RateLimit),
    screen: ProgramScreen {
        blocking: None,
        state: StateReader::Notice(read),
        input_box,
        typed: Some(typed),
        box_closed: true,
        lines: &LINES,
    },
    start: Start {
        setup: Setup::Untouched,
        home: None,
        before_brief: BeforeBrief::Nothing,
        args: None,
        log_flag: None,
        resume: None,
        resume_word: "--resume",
        coordinator: Coordinator::No,
        t3code: None,
    },
};

pub(super) const LINES: Lines = Lines {
    alert_icons: true,
    // Its notices are Alert titles: a title leads its line, so a reply that mentions one
    // mid-sentence is not a notice.
    rate_limit: |l| {
        let wait = retry_in(l);
        let t = notice_text(l).to_lowercase();
        (t.starts_with("rate limit") || t.starts_with("retry after") || wait.is_some())
            .then(|| wait.unwrap_or(RL_DEFAULT))
    },
    out_of_quota: |l| titled(l, &["quota exhausted", "usage limit", "usage paused"]),
    context_full: |l| devin_context_pct(l).is_some_and(|p| p >= 90.0),
    error: |l| {
        titled(
            l,
            &[
                "something went wrong",
                "send a message to continue",
                "api error",
                "an internal error",
                "an unexpected error",
                "connection error",
                "response truncated",
            ],
        )
    },
};

/// `line` opens with one of `titles`, past its icon: Devin's replies are bare indented prose, so
/// one mid-sentence proves nothing.
fn titled(line: &str, titles: &[&str]) -> bool {
    let t = notice_text(line).to_lowercase();
    titles.iter().any(|p| t.starts_with(p))
}

fn read(screen: &str, now: DateTime<Utc>, _: chrono::FixedOffset) -> Option<Screen> {
    let (state, until, fixed) = devin_screen(screen, now)?;
    Some(Screen {
        state,
        until,
        fixed,
        signal: "rate_limit",
    })
}

/// Several queued messages read as an empty text: the hint says they are there.
fn typed(ansi: &str) -> Option<bool> {
    let plain = plain(ansi);
    queued_text(&plain).map(|t| !t.is_empty() || plain.contains("Press Enter to send queued"))
}

/// `❭` stays drawn while it works, then holding "Guide Devin while it works" under an `(esc`
/// spinner.
fn input_box(screen: &str) -> bool {
    let tail = last_said(screen);
    !tail.iter().any(|l| l.contains("(esc"))
        && tail.iter().any(|l| {
            l.trim_start()
                .strip_prefix('❭')
                .is_some_and(|r| !r.trim_start().starts_with("Guide Devin"))
        })
}

/// The message waiting in a Devin input box, read off the screen: the box is the
/// rule-bounded block directly above the model footer (`… Context: …`), the message the
/// lines from `❭` on. `None` when no box can be located; `Some("")` for an empty box.
pub(crate) fn queued_text(screen: &str) -> Option<String> {
    let lines: Vec<&str> = screen.lines().collect();
    let rule = |l: &str| l.starts_with(&"─".repeat(10));
    let hold = ["Guide Devin while it works", "Ask Devin to build features"];
    let f = lines
        .iter()
        .rposition(|l| l.contains("Context: ") && !l.starts_with(char::is_whitespace))?;
    if f == 0 || !rule(lines[f - 1]) {
        return None;
    }
    let t = (0..f - 1).rev().find(|&i| rule(lines[i]))?;
    let body = &lines[t + 1..f - 1];
    let s = body.iter().position(|l| l.trim_start().starts_with('❭'))?;
    let first = body[s]
        .trim_start()
        .trim_start_matches('❭')
        .trim()
        .to_string();
    if first.starts_with("Press Enter to send queued") {
        // A busy turn holds its queued messages above the box as `○ ` lines; exactly one
        // is the text, several are ambiguous and are not re-sent.
        let mut ring = Vec::new();
        for l in lines[..t].iter().rev() {
            if let Some(m) = l.trim_start().strip_prefix("○ ") {
                ring.push(m.trim().to_string());
            } else if !l.trim().is_empty() {
                break;
            }
        }
        return if ring.len() == 1 {
            Some(ring.swap_remove(0))
        } else {
            Some(String::new())
        };
    }
    if !hold.iter().any(|h| first.starts_with(h)) {
        let mut parts = vec![first];
        for l in &body[s + 1..] {
            let l = l.trim();
            if !l.is_empty() {
                parts.push(l.to_string());
            }
        }
        return Some(parts.join(" "));
    }
    Some(String::new())
}

/// What a Devin screen says about the program, when herdr's own status cannot be trusted:
/// after a rate-limit notice herdr may keep a Devin pane `working` (or call it `done`) while
/// it sits at its input box. `Blocked` with the reset is the rate-limit notice as the last
/// thing above an idle box, until the reset; past the reset, or an empty box with no spinner,
/// is `Idle`; a spinner or the busy box is `Working`. `None`: no box found, or text typed in it.
/// The third field says the reset is a clock time off the screen, not a countdown from `now`.
pub(crate) fn devin_screen(
    screen: &str,
    now: DateTime<Utc>,
) -> Option<(AgentState, Option<DateTime<Utc>>, bool)> {
    let lines: Vec<&str> = screen.lines().collect();
    let rule = |l: &str| l.starts_with(&"─".repeat(10));
    let top = (0..lines.len().saturating_sub(1))
        .rev()
        .find(|&i| rule(lines[i]) && lines[i + 1].trim_start().starts_with('❭'))?;
    let input = lines[top + 1].trim_start().trim_start_matches('❭').trim();
    let spinner = lines[top.saturating_sub(4)..]
        .iter()
        .any(|l| l.contains("(esc"));
    if spinner || input.starts_with("Guide Devin while it works") {
        return Some((AgentState::Working, None, false));
    }
    if !(input.is_empty() || input.starts_with("Ask Devin to build features")) {
        return None;
    }
    // The last block above the box: the program's notice opens it with an alert icon. Newer
    // Devins draw the working directory (`● ~/…`) between it and the box.
    let cwd = |l: &str| {
        l.trim_start()
            .strip_prefix('●')
            .is_some_and(|p| p.trim_start().starts_with(['~', '/']))
    };
    let block: Vec<&str> = lines[..top]
        .iter()
        .rev()
        .skip_while(|l| l.trim().is_empty())
        .skip_while(|l| cwd(l))
        .skip_while(|l| l.trim().is_empty())
        .take_while(|l| !l.trim().is_empty())
        .copied()
        .collect();
    // A warning icon: `✓`/`ℹ` open every tool line and info, and a command may name the phrase.
    let limited = block.last().is_some_and(|l| {
        alert_icon(l)
            && !["✓", "ℹ", "[i]"]
                .iter()
                .any(|i| l.trim_start().starts_with(i))
    }) && block
        .iter()
        .any(|l| l.to_lowercase().contains("rate limit"));
    if !limited {
        return Some((AgentState::Idle, None, false));
    }
    let fixed = block.iter().find_map(|l| reset_at(l, now));
    let until = fixed
        .or_else(|| block.iter().find_map(|l| retry_in(l)).map(|w| now + w))
        .unwrap_or(now + RL_DEFAULT);
    let state = if now < until {
        AgentState::Blocked
    } else {
        AgentState::Idle
    };
    Some((state, Some(until), fixed.is_some()))
}

/// Devin's `(at 15:01 UTC)`: the reset as a clock time, from 20 h before `now` to 4 h after.
pub(crate) fn reset_at(line: &str, now: DateTime<Utc>) -> Option<DateTime<Utc>> {
    let rest = &line[line.find("(at ")? + 4..];
    let (hm, tail) = rest.split_once(' ')?;
    if !tail.starts_with("UTC") {
        return None;
    }
    let (h, m) = hm.split_once(':')?;
    let t = chrono::NaiveTime::from_hms_opt(h.parse().ok()?, m.parse().ok()?, 0)?;
    let at = now.date_naive().and_time(t).and_utc();
    // A reset is minutes to hours ahead; one far behind is an old notice still on screen.
    Some(if at < now - Duration::hours(20) {
        at + Duration::days(1)
    } else if at > now + Duration::hours(4) {
        at - Duration::days(1)
    } else {
        at
    })
}

/// Devin's footer `Context: N / M tokens (P%)`: the percent inside the parens.
fn devin_context_pct(line: &str) -> Option<f64> {
    let low = line.to_lowercase();
    let rest = &low[low.find("context:")?..];
    let t = rest.find("tokens")?;
    if !rest[..t].contains('/') {
        return None;
    }
    let p = rest[t..].find('(')? + t + 1;
    rest[p..].split('%').next()?.trim().parse().ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::stuck::tests::{LIMIT, devin, utc};

    #[test]
    fn a_devin_rate_limit_above_its_working_directory_line_is_blocked() {
        // Devin 2026-12 draws the working directory between its last block and the box.
        let s = " \u{25b2} Something went wrong\n   Reached free model rate limit. Upgrade to Max for higher limits, or switch to a different model. Your limit will reset in 49 minutes (at 15:01 UTC). Send a message to retry\n\n \u{25cf} ~/worktrees/app/dv-1\n────────────────────\n\u{276d} Ask Devin to build features, fix bugs, or work on your code\n────────────────────\nSWE-2.1 Medium \u{b7} bypass";
        assert_eq!(
            devin_screen(s, utc(14, 12)),
            Some((AgentState::Blocked, Some(utc(15, 1)), true))
        );
        // The line alone is a pane at its prompt.
        let idle =
            " \u{25cf} /work/app/dv-1\n────────────────────\n\u{276d} \n────────────────────";
        assert_eq!(
            devin_screen(idle, utc(14, 12)),
            Some((AgentState::Idle, None, false))
        );
    }

    #[test]
    fn a_devin_rate_limit_screen_is_blocked_until_its_reset_then_idle() {
        let s = devin(LIMIT, "Ask Devin to build features");
        let reset = Some(utc(15, 1));
        assert_eq!(
            devin_screen(&s, utc(14, 51)),
            Some((AgentState::Blocked, reset, true))
        );
        // Past the reset the same screen is a pane at its prompt.
        assert_eq!(
            devin_screen(&s, utc(15, 2)),
            Some((AgentState::Idle, reset, true))
        );
        // A notice left on screen half a day after its reset is old, not tomorrow's.
        assert_eq!(
            devin_screen(&s, utc(23, 30)),
            Some((AgentState::Idle, reset, true))
        );
        // An empty box reads the same.
        assert_eq!(
            devin_screen(&devin(LIMIT, ""), utc(14, 51)),
            Some((AgentState::Blocked, reset, true))
        );
        // Without the clock time the countdown counts from now.
        let rel = devin(
            " ▲ Something went wrong\n   Reached free model rate limit. Your limit will reset in 10 minutes. Send a message to retry",
            "",
        );
        assert_eq!(
            devin_screen(&rel, utc(14, 0)),
            Some((AgentState::Blocked, Some(utc(14, 10)), false))
        );
    }

    #[test]
    fn a_devin_at_its_prompt_is_idle_and_one_with_a_spinner_is_working() {
        let idle = devin(
            " ✓ Edited ./a.rs +1\n\nDone: the PR is open.\n",
            "Ask Devin to build features",
        );
        assert_eq!(
            devin_screen(&idle, utc(14, 0)),
            Some((AgentState::Idle, None, false))
        );
        let busy = devin(
            " ✓ Edited ./a.rs +1\n\n⠈⠃ Thinking · 2m 45s (esc twice to interrupt)",
            "Guide Devin while it works",
        );
        assert_eq!(
            devin_screen(&busy, utc(14, 0)),
            Some((AgentState::Working, None, false))
        );
        // A notice above a busy box is history: the turn resumed.
        let resumed = devin(
            &format!("{LIMIT}\n⠈⠃ Thinking · 5s (esc twice to interrupt)"),
            "Guide Devin while it works",
        );
        assert_eq!(
            devin_screen(&resumed, utc(14, 51)),
            Some((AgentState::Working, None, false))
        );
        // A notice further up, the agent's later work below it: not limited.
        let later = devin(
            &format!("{LIMIT}\n ✓ Ran agent-fleet read\n"),
            "Ask Devin to build features",
        );
        assert_eq!(
            devin_screen(&later, utc(14, 51)),
            Some((AgentState::Idle, None, false))
        );
        // A tool line naming the phrase is no notice.
        let tool = devin(" ✓ Ran rg 'rate limit' src", "Ask Devin to build features");
        assert_eq!(
            devin_screen(&tool, utc(14, 0)),
            Some((AgentState::Idle, None, false))
        );
        // Text typed in the box, or no box: nothing to say.
        assert_eq!(
            devin_screen(&devin("x", "half a sentence"), utc(14, 0)),
            None
        );
        assert_eq!(devin_screen("plain output\n", utc(14, 0)), None);
        // Prose quoting the phrase is not a notice.
        let prose = devin(
            "The rate limit resets in 3 minutes, I said.",
            "Ask Devin to build features",
        );
        assert_eq!(
            devin_screen(&prose, utc(14, 0)),
            Some((AgentState::Idle, None, false))
        );
    }

    #[test]
    fn the_input_box_holds_the_queued_and_the_pasted() {
        let screen = "○ do the thing\n──────────────\n❭ Press Enter to send queued\n──────────────\nSWE-2 High · Context: 1,000 / 200,000 tokens (1%)\n";
        assert_eq!(queued_text(screen).as_deref(), Some("do the thing"));
        let two = "○ one\n○ two\n──────────────\n❭ Press Enter to send queued\n──────────────\nSWE-2 High · Context: 1,000 / 200,000 tokens (1%)\n";
        assert_eq!(queued_text(two).as_deref(), Some(""));
        let empty = "──────────────\n❭ Guide Devin while it works\n──────────────\nSWE-2 High · Context: 1,000 / 200,000 tokens (1%)\n";
        assert_eq!(queued_text(empty).as_deref(), Some(""));
        assert!(queued_text("no box here").is_none());
    }
}
