//! Devin's CLI. In code, not a file: its screen, its footer and its protobuf quota need parsing.

use std::path::{Path, PathBuf};

use chrono::{DateTime, Duration, Utc};
use serde_json::Value;

use super::account::{Account, Gate, Quota, QuotaFile, Run, Sessions};
use super::screen::{
    Lines, ProgramScreen, RL_DEFAULT, Screen, StateReader, alert_icon, last_said, notice_text,
    plain, retry_in,
};
use super::start::{BeforeBrief, Coordinator, Guard, Setup, Start};
use super::{Commands, Compaction, Offer, OneShot, Program, TokenLog};
use crate::event::{AgentQuota, AgentState, QuotaWindow, StuckCause};

pub(super) const DEVIN: Program = Program {
    kind: "devin",
    title: "Devin",
    process: "devin",
    offered: Offer::Rules,
    queues_input: false,
    takes_in: false,
    token_log: TokenLog::No,
    conversations: &[],
    compaction: Compaction::After,
    cache_dir: Some("devin"),
    ends_turn_with: Some(StuckCause::RateLimit),
    turn_prompt: None,
    stop_check: false,
    typed: None,
    newline: None,
    screen: ProgramScreen {
        blocking: None,
        state: StateReader::Notice(read),
        input_box,
        typed: Some(typed),
        box_closed: true,
        box_hints: false,
        lines: &LINES,
    },
    start: Start {
        setup: Setup::Untouched,
        home: None,
        before_brief: BeforeBrief::Nothing,
        first_message: None,
        session_file: None,
        args: None,
        proof: None,
        log_flag: None,
        resume: None,
        resume_word: "--resume",
        says_late: false,
        command_env: None,
        coordinator: Coordinator::USUAL,
        guard: Guard::ByHand,
        strongest: &[],
        t3code: None,
    },
    skills: None,
    account: Account {
        quota: Quota::File(QuotaFile {
            dir: cache_dir,
            name: ("user_status.", "bin"),
            last: None,
            read: quota,
            // It writes the file anew when one starts, too.
            refresh: Some(Run {
                args: &["auth", "status"],
                every: std::time::Duration::from_secs(15 * 60),
                limit: std::time::Duration::from_secs(30),
            }),
        }),
        gate: Gate::Spent,
        shared_rate_limit: true,
        account_per_home: false,
        endpoint: None,
        sessions: Sessions::Devin,
    },
    version_of: None,
    model_words: None,
    asking: super::Asking {
        levels: &[
            &["--permission-mode", "accept-edits"],
            &["--permission-mode", "smart"],
            &["--permission-mode", "dangerous"],
        ],
        signalled: false,
        questions: &[],
    },
    detaching: None,
    commands: Commands {
        admin: &[],
        one_shot: OneShot::No,
        package: None,
    },
    sign_in: None,
};

pub(super) const LINES: Lines = Lines {
    session_list: |_| false,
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
fn typed(ansi: &str) -> Option<String> {
    let plain = plain(ansi);
    let mut text: String = queued_text(&plain)?.split_whitespace().collect();
    if text.is_empty() && plain.contains("Press Enter to send queued") {
        text.push_str("queued");
    }
    Some(text)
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

/// The message waiting in a Devin input box, read off the screen: the footer is the
/// line directly under the screen's last rule, and the box the rule-bounded block directly
/// above it, the message the lines from `❭` on. `None` when no box can be located;
/// `Some("")` for an empty box.
pub(crate) fn queued_text(screen: &str) -> Option<String> {
    let lines: Vec<&str> = screen.lines().collect();
    let rule = |l: &str| l.starts_with(&"─".repeat(10));
    let hold = ["Guide Devin while it works", "Ask Devin to build features"];
    let bottom = (0..lines.len()).rev().find(|&i| rule(lines[i]))?;
    let f = bottom + 1;
    if f >= lines.len() || !devin_footer(lines[f]) {
        return None;
    }
    let t = (0..bottom).rev().find(|&i| rule(lines[i]))?;
    let body = &lines[t + 1..bottom];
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

/// Devin's model footer, old or new, known by its shape once its place is known.
fn devin_footer(line: &str) -> bool {
    !line.starts_with(char::is_whitespace) && (line.contains(" · ") || line.contains("Context: "))
}

/// Devin's footer: either `Context: N / M tokens (P%)` or `… Nk (P%)`.
fn devin_context_pct(line: &str) -> Option<f64> {
    if devin_footer(line) && !line.contains("Context: ") {
        let (_, pct) = line.trim_end().rsplit_once('(')?;
        return pct.strip_suffix("%)")?.trim().parse().ok();
    }
    let low = line.to_lowercase();
    let rest = &low[low.find("context:")?..];
    let t = rest.find("tokens")?;
    if !rest[..t].contains('/') {
        return None;
    }
    let p = rest[t..].find('(')? + t + 1;
    rest[p..].split('%').next()?.trim().parse().ok()
}

/// Devin's `cli` data dir.
pub(crate) fn cli_dir() -> Option<PathBuf> {
    xdg("XDG_DATA_HOME", ".local/share", "devin-cli")
}

/// Devin's `cli` cache dir.
pub(crate) fn cache_dir() -> Option<PathBuf> {
    xdg("XDG_CACHE_HOME", ".cache", "devin-cache")
}

fn xdg(var: &str, default: &str, test: &str) -> Option<PathBuf> {
    if cfg!(test) {
        // A test never reads, much less deletes from, a real Devin.
        return crate::tmpdir::base().map(|t| t.join(test));
    }
    let home = crate::tmpdir::home()?;
    Some(cli_under(&home, std::env::var_os(var), default))
}

/// Devin follows the XDG layout on macOS too, never `~/Library`: `$<var>`, else
/// `~/<default>`, then `devin/cli`.
pub(crate) fn cli_under(home: &Path, var: Option<std::ffi::OsString>, default: &str) -> PathBuf {
    var.map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .unwrap_or_else(|| home.join(default))
        .join("devin/cli")
}

/// The `devin auth status` answer the CLI cached.
fn quota(host: &str, file: &str) -> Option<AgentQuota> {
    let v: Value = serde_json::from_str(file).ok()?;
    let read_at = DateTime::from_timestamp(v["fetched_at_secs"].as_i64()?, 0)?;
    let raw = b64(v["payload"].as_str()?)?;
    let plan = bytes_at(&raw, 13)?;
    // The plan name ("Pro") is a string under field 1's sub-message, field 2.
    let plan_name = bytes_at(plan, 1)
        .and_then(|b| bytes_at(b, 2))
        .and_then(|b| std::str::from_utf8(b).ok())
        .filter(|n| !n.is_empty() && n.chars().all(|c| c.is_alphanumeric() || c == ' '))
        .map(str::to_string);
    let remaining = |n| varint_at(plan, n).unwrap_or(0); // proto3 omits zeros
    let (day, week) = (remaining(14), remaining(15));
    let used = |r: u64| (100.0 - r as f64).clamp(0.0, 100.0);
    let resets = |n| varint_at(plan, n).and_then(|s| DateTime::from_timestamp(s as i64, 0));
    Some(AgentQuota {
        host: host.into(),
        kind: "devin".into(),
        windows: vec![
            QuotaWindow {
                name: "day".into(),
                used_pct: used(day),
                resets_at: resets(17),
            },
            QuotaWindow {
                name: "week".into(),
                used_pct: used(week),
                resets_at: resets(18),
            },
        ],
        plan: plan_name,
        exhausted: day == 0 || week == 0,
        read_at,
    })
}

/// A decoded protobuf field value.
enum Pb<'a> {
    V(u64),
    B(&'a [u8]),
}

fn varint_at(b: &[u8], want: u64) -> Option<u64> {
    match find(b, want)? {
        Pb::V(v) => Some(v),
        _ => None,
    }
}

fn bytes_at(b: &[u8], want: u64) -> Option<&[u8]> {
    match find(b, want)? {
        Pb::B(v) => Some(v),
        _ => None,
    }
}

/// Field `want`'s value in the protobuf message `b`.
fn find<'a>(b: &'a [u8], want: u64) -> Option<Pb<'a>> {
    let mut at = 0;
    while at < b.len() {
        let tag = varint(b, &mut at)?;
        let (num, wire) = (tag >> 3, tag & 7);
        match wire {
            0 => {
                let v = varint(b, &mut at)?;
                if num == want {
                    return Some(Pb::V(v));
                }
            }
            2 => {
                let n = varint(b, &mut at)? as usize;
                let end = at.checked_add(n)?;
                let s = b.get(at..end)?;
                if num == want {
                    return Some(Pb::B(s));
                }
                at = end;
            }
            1 | 5 => {
                at = at.checked_add(if wire == 1 { 8 } else { 4 })?;
                if at > b.len() {
                    return None;
                }
            }
            _ => return None,
        }
    }
    None
}

fn varint(b: &[u8], at: &mut usize) -> Option<u64> {
    let mut v = 0;
    for i in 0..10 {
        let byte = *b.get(*at)?;
        *at += 1;
        v |= ((byte & 0x7f) as u64) << (7 * i);
        if byte & 0x80 == 0 {
            return Some(v);
        }
    }
    None
}

/// Standard base64, padding optional; no crate for a few lines.
fn b64(s: &str) -> Option<Vec<u8>> {
    let val = |c: u8| -> Option<u8> {
        match c {
            b'A'..=b'Z' => Some(c - b'A'),
            b'a'..=b'z' => Some(c - b'a' + 26),
            b'0'..=b'9' => Some(c - b'0' + 52),
            b'+' => Some(62),
            b'/' => Some(63),
            _ => None,
        }
    };
    let bytes: Vec<u8> = s
        .bytes()
        .filter(|b| !b.is_ascii_whitespace() && *b != b'=')
        .collect();
    let mut out = Vec::with_capacity(bytes.len() * 3 / 4);
    for chunk in bytes.chunks(4) {
        if chunk.len() == 1 {
            return None;
        }
        let n = chunk
            .iter()
            .try_fold(0u32, |n, &c| Some((n << 6) | val(c)? as u32))?
            << (6 * (4 - chunk.len()));
        for i in 0..chunk.len() - 1 {
            out.push((n >> (16 - 8 * i)) as u8);
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::stuck::tests::{LIMIT, devin, utc};
    use serde_json::json;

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
        assert_eq!(devin_context_pct(screen.lines().last().unwrap()), Some(1.0));
        let two = "○ one\n○ two\n──────────────\n❭ Press Enter to send queued\n──────────────\nSWE-2 High · Context: 1,000 / 200,000 tokens (1%)\n";
        assert_eq!(queued_text(two).as_deref(), Some(""));
        let empty = "──────────────\n❭ Guide Devin while it works\n──────────────\nSWE-2 High · Context: 1,000 / 200,000 tokens (1%)\n";
        assert_eq!(queued_text(empty).as_deref(), Some(""));
        assert!(queued_text("no box here").is_none());
    }

    fn new_footer_screen(model: &str, input: &str) -> String {
        let rule = "─".repeat(40);
        format!(
            "output\n{rule}\n❭ {input}\n{rule}\n{model} · bypass                                   67k (26%)\n"
        )
    }

    #[test]
    fn a_resting_devin_with_the_new_footer_has_an_empty_input_box() {
        let screen = "──────────────── … ─ Require explicit, operator-authorized G… ─\n❭ Ask Devin to build features, fix bugs, or work on your code\n─────────────────────────────────────────────────────────────────\nSWE-2.1 Medium · bypass                                   163k (62%)\n";
        assert_eq!(queued_text(screen).as_deref(), Some(""));
        assert_eq!(
            devin_context_pct(screen.lines().last().unwrap()),
            Some(62.0)
        );
    }

    #[test]
    fn a_working_devin_3000_18_13_footer_comes_from_a_live_screen() {
        // The last six lines of a live working pane of devin 3000.18.13, read with
        // `agent-fleet peek`; its task title is stripped and long spaces squeezed.
        let working = concat!(
            "\n",
            "⠤⠄ Thinking · 2m 38s (esc twice to interrupt)\n",
            "──────────────────────────────────────── <task title> ─\n",
            "❭ Guide Devin while it works\n",
            "────────────────────────────────────────\n",
            "SWE-2.1 Medium · bypass                                   67k (26%)\n",
        );
        assert_eq!(queued_text(working).as_deref(), Some(""));
    }

    #[test]
    fn the_new_footer_returns_a_draft_and_a_queued_message() {
        let draft = new_footer_screen("SWE-2.1 Medium", "half a sentence");
        assert_eq!(queued_text(&draft).as_deref(), Some("half a sentence"));

        let rule = "─".repeat(40);
        let queued = format!(
            "○ do the thing\n{rule}\n❭ Press Enter to send queued\n{rule}\nSWE-2.1 Medium · bypass                                   67k (26%)\n"
        );
        assert_eq!(queued_text(&queued).as_deref(), Some("do the thing"));
    }

    #[test]
    fn the_new_footer_reads_another_model_and_never_a_quoted_box() {
        let other = new_footer_screen("GPT-5.2 Codex", "Ask Devin to build features");
        assert_eq!(queued_text(&other).as_deref(), Some(""));
        assert_eq!(devin_context_pct(other.lines().last().unwrap()), Some(26.0));

        let rule = "─".repeat(40);
        let quoted = format!(
            "{rule}\n❭ a draft in a quoted box\n{rule}\nSWE-2.1 Medium · bypass                                   67k (26%)\noutput quoting it\n{rule}\nnot the model footer\n"
        );
        assert_eq!(queued_text(&quoted), None);

        let indented = format!(
            "{rule}\n❭ Ask Devin to build features\n{rule}\n  SWE-2.1 Medium · bypass                                   67k (26%)\n"
        );
        assert_eq!(queued_text(&indented), None);
    }

    #[test]
    fn the_short_footer_is_full_at_ninety_percent() {
        for pct in [90, 99, 100] {
            let line =
                format!("SWE-2.1 Medium · bypass                                   180k ({pct}%)");
            assert!((LINES.context_full)(&line), "{line}");
        }
        let line = "SWE-2.1 Medium · bypass                                   178k (89%)";
        assert!(!(LINES.context_full)(line));
    }

    fn varint(mut v: u64, out: &mut Vec<u8>) {
        loop {
            let b = (v & 0x7f) as u8;
            v >>= 7;
            if v == 0 {
                out.push(b);
                return;
            }
            out.push(b | 0x80);
        }
    }

    fn b64e(bytes: &[u8]) -> String {
        const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
        let mut s = String::new();
        for c in bytes.chunks(3) {
            let n = c.iter().fold(0u32, |n, &b| (n << 8) | b as u32) << (8 * (3 - c.len()));
            for i in 0..=c.len() {
                s.push(T[(n >> (18 - 6 * i) & 63) as usize] as char);
            }
            s.extend(std::iter::repeat_n('=', 3 - c.len()));
        }
        s
    }

    #[test]
    fn devin_walks_the_protobuf() {
        let mut inner = Vec::new();
        // field 1: {2: "Pro"} — the plan name
        let mut sub = Vec::new();
        varint(2 << 3 | 2, &mut sub);
        varint(3, &mut sub);
        sub.extend(b"Pro");
        varint(1 << 3 | 2, &mut inner);
        varint(sub.len() as u64, &mut inner);
        inner.extend(&sub);
        for (n, v) in [
            (14, 30),             // daily remaining %
            (15, 80),             // weekly remaining %
            (16, (-5i64) as u64), // overage micros: a negative int64, 10-byte varint
            (17, 1_800_000_000),
            (18, 1_800_500_000),
        ] {
            varint(n << 3, &mut inner);
            varint(v, &mut inner);
        }
        let mut msg = Vec::new();
        varint(13 << 3 | 2, &mut msg);
        varint(inner.len() as u64, &mut msg);
        msg.extend(&inner);
        let file = json!({ "version": 1, "identity_digest": "x",
            "fetched_at_secs": 1_799_000_000, "payload": b64e(&msg) })
        .to_string();
        let q = quota("h", &file).unwrap();
        assert_eq!(q.kind, "devin");
        assert!(!q.exhausted);
        assert_eq!(q.plan.as_deref(), Some("Pro"));
        assert_eq!(
            q.read_at,
            DateTime::from_timestamp(1_799_000_000, 0).unwrap()
        );
        assert_eq!(
            q.windows
                .iter()
                .map(|w| (w.name.as_str(), w.used_pct as u32, w.resets_at.is_some()))
                .collect::<Vec<_>>(),
            [("day", 70, true), ("week", 20, true)]
        );
    }

    #[test]
    fn devin_an_absent_remaining_percent_is_exhausted() {
        let mut inner = Vec::new();
        varint(15 << 3, &mut inner);
        varint(50, &mut inner); // only the weekly field is present
        let mut msg = Vec::new();
        varint(13 << 3 | 2, &mut msg);
        varint(inner.len() as u64, &mut msg);
        msg.extend(&inner);
        let file = json!({ "fetched_at_secs": 1, "payload": b64e(&msg) }).to_string();
        let q = quota("h", &file).unwrap();
        assert!(q.exhausted, "no daily field = 0 remaining");
        assert_eq!(q.windows[0].used_pct, 100.0);
        assert_eq!(q.windows[1].used_pct, 50.0);
        assert_eq!(q.plan, None);
    }

    #[test]
    fn b64_decodes_what_it_encoded() {
        let bytes: Vec<u8> = (0..=255u8).collect();
        assert_eq!(b64(&b64e(&bytes)).unwrap(), bytes);
        assert_eq!(b64("aGk").unwrap(), b"hi");
        assert_eq!(b64("aGk=").unwrap(), b"hi");
        assert!(b64("!bad").is_none());
        assert!(b64("a").is_none());
    }
}
