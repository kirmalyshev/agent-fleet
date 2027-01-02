//! OpenAI's Codex CLI. In code, not a file: its config is TOML built per run, and its notices
//! carry clock times.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use chrono::{DateTime, Duration, Utc};
use serde_json::Value;

use super::account::{Account, Endpoint, Gate, Quota, QuotaFile, Sessions, ts};
use super::screen::{
    Blocking, Lines, ProgramScreen, Screen, StateReader, USUAL, bottom, draft, prompt_glyph_shows,
};
use super::start::{At, BeforeBrief, Coordinator, Guard, Old, SessionFile, Setup, Start, kept};
use super::{Commands, Compaction, Offer, OneShot, PersonalSkills, Program, TokenLog};
use crate::event::{AgentQuota, AgentState, QuotaWindow, StuckCause};

pub(crate) mod guard;

pub(super) const CODEX: Program = Program {
    kind: "codex",
    title: "Codex",
    process: "codex",
    offered: Offer::Rules,
    queues_input: false,
    takes_in: false,
    token_log: TokenLog::Rollouts(rollouts),
    conversations: &["sessions", "archived_sessions"],
    compaction: Compaction::Before,
    cache_dir: Some("codex"),
    ends_turn_with: Some(StuckCause::Quota),
    turn_prompt: None,
    stop_check: false,
    typed: None,
    newline: Some("\n"),
    screen: ProgramScreen {
        blocking: Some(Blocking::Code(blocking)),
        state: StateReader::Notice(codex_screen),
        input_box: prompt_glyph_shows,
        typed: Some(typed),
        box_closed: false,
        box_hints: false,
        lines: &LINES,
    },
    start: Start {
        setup: Setup::Codex,
        home: Some(("CODEX_HOME", ".codex")),
        before_brief: BeforeBrief::NoBlockingScreen,
        first_message: Some(&["--", "{line}"]),
        session_file: Some(SessionFile {
            env: "CODEX_HOME",
            dot: ".codex",
            folders: session_folders,
            said: user_said,
        }),
        args: Some(args),
        proof: Some(crate::program::start::Proof {
            env: &guard::ENV,
            ask: guard::proof,
        }),
        log_flag: None,
        resume: Some(resume),
        resume_word: "resume",
        says_late: true,
        command_env: None,
        coordinator: Coordinator::ByPath(&["--", RIGHTS]),
        guard: Guard::OnStart(Some(guard::start)),
        strongest: &[],
        t3code: Some("codex"),
    },
    skills: Some(PersonalSkills {
        var: None,
        dot: ".agents",
    }),
    account: Account {
        quota: Quota::File(QuotaFile {
            dir: sessions,
            name: ("", "jsonl"),
            last: Some(256 * 1024),
            read: quota,
            refresh: None,
        }),
        gate: Gate::Spent,
        shared_rate_limit: false,
        account_per_home: false,
        endpoint: Some(endpoint),
        sessions: Sessions::Unknown,
    },
    version_of: None,
    model_words: Some(model_words),
    asking: super::Asking {
        levels: &[
            &["--approve-for-me"],
            &["--dangerously-bypass-approvals-and-sandbox"],
        ],
        signalled: false,
        questions: &[],
    },
    detaching: None,
    commands: Commands {
        admin: &[],
        one_shot: OneShot::Word("exec"),
        package: Some("@openai/codex"),
    },
    sign_in: None,
};

pub(super) const LINES: Lines = Lines {
    out_of_quota: |l| l.to_lowercase().contains("usage limit"),
    context_full: |l| codex_context_pct(l).is_some_and(|p| p <= 10.0),
    ..USUAL
};

/// `gpt-6.1-sol` is `GPT-6.1 Sol`.
fn model_words(id: &str) -> Option<String> {
    let mut parts = id.strip_prefix("gpt-")?.split('-');
    let version = parts.next()?;
    version.starts_with(|c: char| c.is_ascii_digit()).then(|| {
        parts.fold(format!("GPT-{version}"), |out, word| {
            let mut chars = word.chars();
            let first = chars.next().map(|c| c.to_ascii_uppercase());
            out + " " + &first.into_iter().chain(chars).collect::<String>()
        })
    })
}

/// The coordinator's first message. By its default rights codex keeps its commands from herdr and
/// the hub, and sits there without the role (seen with 0.161.0).
const RIGHTS: &str = "{prompt} If your sandbox keeps `agent-fleet` commands from running, or \
    from reaching herdr or the hub, do not go on: tell the person that the coordinator needs full \
    access in codex, best by a profile of its own (`args = [\"--sandbox\", \
    \"danger-full-access\", \"--ask-for-approval\", \"never\"]`) started with `agent-fleet spawn \
    --level root-coordinator --profile <name>`, else by `sandbox_mode = \"danger-full-access\"` and \
    `approval_policy = \"never\"` in codex's `config.toml`, which opens every codex they start. \
    {opening}";

/// Its box has no rule around it: it ends at the first blank line.
fn typed(ansi: &str) -> Option<String> {
    let start = |plain: &[String]| plain.iter().rposition(|l| l.trim_start().starts_with('›'));
    draft(ansi, &['›'], start, |l| l.trim().is_empty())
}

/// Why codex's unreviewed-hook startup screen blocks an agent (#368).
pub(crate) const HOOK_REVIEW_CAUSE: &str = "codex wants a hook reviewed before it runs: the operator decides (trust it in codex once, or remove the hook)";

/// Why codex's "Approaching rate limits" model-switch picker holds an agent (#385).
pub(crate) const SWITCH_PICKER_CAUSE: &str = "codex asks to switch models before its rate limit";

/// Its startup screens for a hook nobody reviewed: every phrase set must show together on one of
/// the screen's last lines (case ignored).
const HOOK_SCREENS: [&[&[&str]]; 2] = [
    &[
        &["⚠", "hook", "review before"],
        &["t trust all", "enter review"],
    ],
    // codex 0.172's first startup dialog for a new or changed hook.
    &[
        &["hooks need review"],
        &["trust all and continue"],
        &["continue without trusting"],
    ],
];

fn blocking(lines: &[String]) -> Option<&'static str> {
    let tail = bottom(lines, 15);
    if switch_picker(tail) {
        return Some(SWITCH_PICKER_CAUSE);
    }
    let shows = |set: &&[&str]| tail.iter().any(|l| set.iter().all(|p| l.contains(p)));
    HOOK_SCREENS
        .iter()
        .any(|sets| sets.iter().all(shows))
        .then_some(HOOK_REVIEW_CAUSE)
}

/// codex 0.172's pre-limit model-switch picker (#385), a blocking screen too: its title alone on
/// a line, then a numbered `Keep current model` option. It shows mid-run as well, on an agent
/// that worked, so it is anchored to its layout: a worker's prose naming it, wrapped or not,
/// is no picker. The watch reads it as quota (`stuck::check`), not a permission wait.
fn switch_picker(tail: &[String]) -> bool {
    let mut lines = tail.iter().map(|l| l.trim_start_matches(['›', '>']).trim());
    lines.any(|l| l == "approaching rate limits")
        && lines.any(|l| {
            l.split_once(". ").is_some_and(|(n, rest)| {
                !n.is_empty()
                    && n.bytes().all(|b| b.is_ascii_digit())
                    && rest.starts_with("keep current model")
            })
        })
}

/// A Codex screen: its usage-limit notice (`■ You've hit your usage limit. … try again at
/// 9:26 PM.`) as the last block above an empty input box is `Blocked` on quota until the
/// local clock time it names; past it, or with anything else above the box, `Idle`; the
/// working line (`esc to interrupt`) is `Working`. The line codex draws over the box is no
/// block. `None`: no box found, or text typed in it.
pub(crate) fn codex_screen(
    screen: &str,
    now: DateTime<Utc>,
    tz: chrono::FixedOffset,
) -> Option<Screen> {
    let lines: Vec<&str> = screen.lines().collect();
    let boxed = |l: &str| l.starts_with("› ") || l == "›";
    let top = (0..lines.len()).rev().find(|&i| boxed(lines[i]))?;
    // Only the footer may follow the box: a prompt line further up is the transcript.
    if lines[top + 1..]
        .iter()
        .filter(|l| !l.trim().is_empty())
        .count()
        > 3
    {
        return None;
    }
    let input = lines[top].trim_start_matches('›').trim();
    let screen = |state, until, fixed| Screen {
        state,
        until,
        fixed,
        signal: "quota",
    };
    // codex from 0.174 on draws a line across the screen above and below the box where the
    // terminal gives it no background colour (#3287). The one above is skipped only with its twin
    // right under the box: a line that closes an answer has none.
    let rule = |l: &str| !l.is_empty() && l.chars().all(|c| c == '─');
    let under = lines.get(top + 1).map(|l| l.trim_end());
    let framed =
        top > 0 && rule(lines[top - 1].trim_end()) && under == Some(lines[top - 1].trim_end());
    let above: Vec<&str> = lines[..top - usize::from(framed)]
        .iter()
        .rev()
        .skip_while(|l| l.trim().is_empty())
        .take_while(|l| !l.trim().is_empty())
        .copied()
        .collect();
    if above.iter().any(|l| l.contains("esc to interrupt")) {
        return Some(screen(AgentState::Working, None, false));
    }
    if !(input.is_empty() || input.starts_with("Ask Codex to do anything")) {
        return None;
    }
    // The notice is one wrapped paragraph opened by the program's `■`.
    let notice = above.iter().rev().copied().collect::<Vec<_>>().join(" ");
    if !(notice.starts_with('■') && notice.to_lowercase().contains("usage limit")) {
        return Some(screen(AgentState::Idle, None, false));
    }
    let until = try_again_at(&notice, now, tz);
    let state = if until.is_none_or(|u| now < u) {
        AgentState::Blocked
    } else {
        AgentState::Idle
    };
    Some(screen(state, until, until.is_some()))
}

/// Codex's `try again at 9:26 PM` (a reset today) or `try again at Dec 4th, 2026 1:15 AM` (on
/// another day), in local wall-clock time. A bare time is the next one within 6 h before `now`
/// to 18 h after (a 5 h window resets hours ahead; an older one is a stale notice).
fn try_again_at(
    notice: &str,
    now: DateTime<Utc>,
    tz: chrono::FixedOffset,
) -> Option<DateTime<Utc>> {
    let low = notice.to_lowercase();
    let rest = &low[low.find("try again at ")? + 13..];
    let words: Vec<&str> = rest
        .split_whitespace()
        .map(|w| w.trim_end_matches(['.', ',']))
        .collect();
    const MONTHS: [&str; 12] = [
        "jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec",
    ];
    let first = *words.first()?;
    let month = MONTHS.iter().position(|m| first.starts_with(m));
    let (date, clock) = match month {
        Some(m) => {
            let day: u32 = words
                .get(1)?
                .trim_end_matches(char::is_alphabetic)
                .parse()
                .ok()?;
            let year: i32 = words.get(2)?.parse().ok()?;
            (
                Some(chrono::NaiveDate::from_ymd_opt(year, m as u32 + 1, day)?),
                words.get(3..5)?,
            )
        }
        None => (None, words.get(0..2)?),
    };
    let (h, m) = clock[0].split_once(':')?;
    let (h, m): (u32, u32) = (h.parse().ok()?, m.parse().ok()?);
    let h = match (clock[1], h) {
        ("am", 12) => 0,
        ("am", h) if h < 12 => h,
        ("pm", 12) => 12,
        ("pm", h) if h < 12 => h + 12,
        _ => return None,
    };
    let day = date.unwrap_or_else(|| now.with_timezone(&tz).date_naive());
    let at = day
        .and_time(chrono::NaiveTime::from_hms_opt(h, m, 0)?)
        .and_local_timezone(tz)
        .single()?
        .with_timezone(&Utc);
    if date.is_some() {
        return Some(at);
    }
    Some(if at < now - Duration::hours(6) {
        at + Duration::days(1)
    } else if at > now + Duration::hours(18) {
        at - Duration::days(1)
    } else {
        at
    })
}

/// Codex's `P% context left` — a count DOWN, so small means full.
fn codex_context_pct(line: &str) -> Option<f64> {
    let low = line.to_lowercase();
    let (before, _) = low.split_once("% context left")?;
    let digits: Vec<char> = before
        .trim_end()
        .chars()
        .rev()
        .take_while(|c| c.is_ascii_digit() || *c == '.')
        .collect();
    if digits.is_empty() {
        return None;
    }
    digits.into_iter().rev().collect::<String>().parse().ok()
}

/// The reset its usage-limit notice names, the notice being the last one on `screen` and
/// whatever is drawn below it.
pub(crate) fn limit_reset(
    screen: &str,
    now: DateTime<Utc>,
    tz: chrono::FixedOffset,
) -> Option<DateTime<Utc>> {
    let notice = screen[screen.rfind('■')?..]
        .split("\n\n")
        .next()
        .unwrap_or_default();
    let notice = notice.split_whitespace().collect::<Vec<_>>().join(" ");
    try_again_at(&notice, now, tz)
}

/// codex asks "Trust this folder?" in every directory its config does not list, and a fresh
/// worktree never is: the brief would land on the dialog. Trust the worktree for this run only;
/// an inline table keys the path whole, where a dotted `-c` key splits it at its dots. The table
/// replaces codex's own `projects` for the run, so the path is keyed as given and as resolved:
/// codex looks up its cwd, which is the real path when the given one runs through a symlink.
/// An outdated codex also asks to update before its prompt, and the brief would wait on that
/// dialog until the spawn times out: the check is off for the run. The guard goes the same way
/// (`guard.rs`).
fn args(at: &At<'_>) -> Result<Vec<String>> {
    let keys: BTreeSet<String> = [at.tree.to_string(), at.real.clone()].into();
    let table: Vec<String> = keys
        .into_iter()
        .map(|k| format!("{}={{trust_level=\"trusted\"}}", toml::Value::String(k)))
        .collect();
    let mut out = vec![
        "-c".into(),
        format!("projects={{{}}}", table.join(",")),
        "-c".into(),
        "check_for_update_on_startup=false".into(),
    ];
    out.extend(guard::start(at).context("the fleet's guard for codex")?);
    Ok(out)
}

/// `resume` is a word of its own there, before the arguments, with the session's id or `--last`.
fn resume(session: &str, args: &[String]) -> Vec<String> {
    let mut rest = args.iter().peekable();
    if rest.next_if(|a| *a == "resume").is_some() {
        rest.next_if(|a| !a.starts_with('-') || *a == "--last");
    }
    let rest: Vec<String> = rest.cloned().collect();
    let mut out = vec!["resume".to_string(), session.to_string()];
    out.extend(kept(&rest, |_| Old::Keep));
    out
}

/// `$CODEX_HOME/sessions`, default `~/.codex/sessions`: a session's log per run.
fn sessions() -> Option<PathBuf> {
    std::env::var_os("CODEX_HOME")
        .map(PathBuf::from)
        .or_else(|| crate::tmpdir::home().map(|h| h.join(".codex")))
        .map(|d| d.join("sessions"))
}

/// `sessions`, for a `home` given: a test's stands in for the user's, and for `$CODEX_HOME`.
fn rollouts(home: &Path) -> PathBuf {
    std::env::var_os("CODEX_HOME")
        .filter(|_| !cfg!(test))
        .map_or_else(|| home.join(".codex"), PathBuf::from)
        .join("sessions")
}

/// The provider its `-c` arguments choose: a later one wins.
fn endpoint(args: &[String], _: &BTreeMap<String, String>) -> Option<Endpoint> {
    let set = |key: &str| {
        args.iter().rev().find_map(|a| {
            let (k, v) = a.split_once('=')?;
            (k == key).then(|| v.trim_matches(['"', '\'']).to_string())
        })
    };
    let provider = set("model_provider")?;
    Some(Endpoint {
        url: set(&format!("model_providers.{provider}.base_url"))?,
        key_var: set(&format!("model_providers.{provider}.env_key"))?,
    })
}

fn window_name(minutes: u64) -> String {
    match minutes {
        300 => "5h".into(),
        1440 => "day".into(),
        10080 => "week".into(),
        n => format!("{n}m"),
    }
}

/// The last token count in a session's log.
fn quota(host: &str, tail: &str) -> Option<AgentQuota> {
    for line in tail.lines().rev() {
        let Ok(v) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        let rl = &v["payload"]["rate_limits"];
        if v["type"] != "event_msg" || v["payload"]["type"] != "token_count" || !rl.is_object() {
            continue;
        }
        let read_at = ts(&v["timestamp"])?;
        let windows: Vec<QuotaWindow> = ["primary", "secondary"]
            .iter()
            .filter_map(|k| {
                let w = &rl[k];
                Some(QuotaWindow {
                    name: window_name(w["window_minutes"].as_u64()?),
                    used_pct: w["used_percent"].as_f64()?,
                    resets_at: ts(&w["resets_at"]),
                })
            })
            .collect();
        if !windows.is_empty() {
            return Some(AgentQuota {
                host: host.into(),
                kind: "codex".into(),
                windows,
                plan: rl["plan_type"].as_str().map(str::to_string),
                exhausted: !rl["rate_limit_reached_type"].is_null(),
                read_at,
            });
        }
    }
    None
}

/// `sessions/<year>/<month>/<day>`, by the local day: the start's, and today's after midnight.
fn session_folders(root: &Path, _: &str, since: DateTime<Utc>) -> Vec<PathBuf> {
    let day = |at: DateTime<Utc>| {
        let day = at
            .with_timezone(&chrono::Local)
            .format("%Y/%m/%d")
            .to_string();
        root.join("sessions").join(day)
    };
    let mut days = vec![day(since), day(Utc::now())];
    days.dedup();
    days
}

fn user_said(entry: &serde_json::Value) -> Option<&serde_json::Value> {
    let said = &entry["payload"];
    (entry["type"] == "response_item" && said["type"] == "message" && said["role"] == "user")
        .then(|| &said["content"])
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::program::screen::{blocking_screen, screen_reader};
    use crate::spawn::tests::{HOOK_REVIEW, HOOKS_DIALOG, SWITCH_PICKER, codex_pane};
    use crate::stuck::tests::{CODEX_LIMIT, codex, utc};
    use serde_json::json;

    #[test]
    fn only_a_known_startup_screen_blocks() {
        let codex = Some("codex");
        assert_eq!(blocking_screen(codex, HOOK_REVIEW), Some(HOOK_REVIEW_CAUSE));
        assert_eq!(
            blocking_screen(codex, HOOKS_DIALOG),
            Some(HOOK_REVIEW_CAUSE)
        );
        assert_eq!(blocking_screen(Some("claude"), HOOKS_DIALOG), None);
        // Only codex shows it: another program's pane quoting the words is prose.
        assert_eq!(blocking_screen(Some("claude"), HOOK_REVIEW), None);
        assert_eq!(blocking_screen(None, HOOK_REVIEW), None);
        // The words scattered over prose lines are no screen.
        let prose = "  A hook can wait for review before it runs;\n  do not trust all of them.\n";
        assert_eq!(blocking_screen(codex, prose), None);
        let prompt = "╭──────────────────────────────╮\n│ >_ OpenAI Codex (v0.172.0) │\n╰──────────────────────────────╯\n\n  Tip: trust all your tests\n\n› Explain this codebase\n\n  ? for shortcuts                100% context left\n";
        assert_eq!(blocking_screen(codex, prompt), None);
        assert_eq!(blocking_screen(codex, ""), None);
    }

    #[test]
    fn the_switch_picker_is_a_blocking_screen() {
        assert_eq!(
            blocking_screen(Some("codex"), SWITCH_PICKER),
            Some(SWITCH_PICKER_CAUSE)
        );
        assert_eq!(blocking_screen(Some("claude"), SWITCH_PICKER), None);
        // The words in prose are no picker: on one line, wrapped over two, or out of order.
        for above in [
            "• Approaching rate limits? I will keep current model settings.",
            "• Handled the \"Approaching rate limits\"\n  picker; the agent picked \"Keep current model\".",
            "• Approaching rate limits\n  then picked: 2. keep current model",
            "  2. Keep current model\n  Approaching rate limits",
        ] {
            assert_eq!(
                blocking_screen(Some("codex"), &codex_pane(above)),
                None,
                "{above}"
            );
        }
    }

    /// #3287: a screen as 0.161 draws it, and as 0.180 does where the terminal gives it no
    /// background colour: a line across the screen above the box and the same one below it.
    fn drawn(above: &str, framed: bool) -> String {
        let line = if framed {
            "─".repeat(119) + "\n"
        } else {
            "\n".to_string()
        };
        format!(
            "• Ran echo done\n  └ (no output)\n\n{above}\n\n{line}› Ask Codex to do anything\n{line}  model default · ~/work/repo\n  ← for agents · ? for shortcuts      ⚠ 1 warning · f2 to view\n"
        )
    }

    #[test]
    fn the_box_of_either_layout_reads_working_at_rest_and_at_the_usage_limit() {
        let cet = chrono::FixedOffset::east_opt(3600).unwrap();
        for (version, framed) in [("0.161", false), ("0.180", true)] {
            for (above, want) in [
                ("• Working (4s • esc to interrupt)", AgentState::Working),
                ("• trial done\n\n  Worked for 32s • 15:46", AgentState::Idle),
                (CODEX_LIMIT, AgentState::Blocked),
            ] {
                let read = codex_screen(&drawn(above, framed), utc(17, 15), cet).unwrap();
                assert_eq!(read.state, want, "{version}: {above}");
            }
        }
    }

    /// #3287: codex 0.180.0 at its usage limit, as captured, an older notice further up: the
    /// last block alone counts.
    #[test]
    fn the_notice_above_a_drawn_box_is_the_last_one() {
        let cet = chrono::FixedOffset::east_opt(3600).unwrap();
        let notice = |at: &str| {
            format!(
                "■ You’ve hit your usage limit. Visit https://chatgpt.com/settings/usage to purchase more credits or try again at {at}."
            )
        };
        let (old, new) = (notice("6:00 PM"), notice("7:05 PM"));
        let screen = drawn(&format!("{old}\n\n\n{new}"), true);
        let read = codex_screen(&screen, utc(16, 0), cet).unwrap();
        assert_eq!(
            (read.state, read.until),
            (AgentState::Blocked, Some(utc(18, 5)))
        );
        let screen = drawn(&format!("{old}\n\n• trial done"), true);
        let read = codex_screen(&screen, utc(16, 0), cet).unwrap();
        assert_eq!(read.state, AgentState::Idle, "{screen}");
    }

    /// #3287: a line across the screen that an answer drew is not the box's: it has no twin
    /// under the box, so an old `esc to interrupt` before it makes nothing work.
    #[test]
    fn a_line_of_an_answer_above_the_box_is_not_skipped() {
        let cet = chrono::FixedOffset::east_opt(3600).unwrap();
        let line = "─".repeat(119);
        let answer = format!("• The screen said (esc to interrupt) then.\n\n{line}");
        for framed in [false, true] {
            let screen = drawn(&answer, framed);
            let read = codex_screen(&screen, utc(17, 15), cet).unwrap();
            assert_eq!(read.state, AgentState::Idle, "{screen}");
        }
        // Touching the box, as no captured screen has it: still no twin under it.
        let close = format!(
            "• It said (esc to interrupt).\n\n{line}\n› Ask Codex to do anything\n\n  footer\n"
        );
        let read = codex_screen(&close, utc(17, 15), cet).unwrap();
        assert_eq!(read.state, AgentState::Idle, "{close}");
    }

    #[test]
    fn a_codex_usage_limit_screen_is_blocked_on_quota_until_its_local_reset() {
        let cet = chrono::FixedOffset::east_opt(3600).unwrap();
        let s = codex(CODEX_LIMIT, "Ask Codex to do anything");
        // 9:26 PM CET is 20:26 UTC.
        let reset = Some(utc(20, 26));
        let at = |now| codex_screen(&s, now, cet).unwrap();
        assert_eq!(
            at(utc(17, 15)),
            Screen {
                state: AgentState::Blocked,
                until: reset,
                fixed: true,
                signal: "quota"
            }
        );
        assert_eq!(at(utc(20, 27)).state, AgentState::Idle, "past its reset");
        // An empty box and a wrapped notice read the same.
        let wrapped = CODEX_LIMIT.replacen(" visit", "\nvisit", 1);
        assert_eq!(
            codex_screen(&codex(&wrapped, ""), utc(17, 15), cet)
                .unwrap()
                .until,
            reset
        );
        // Early morning, the time names this evening... and just after midnight, last night's.
        assert_eq!(at(utc(4, 0)).until, reset);
        assert_eq!(at(utc(23, 30)).state, AgentState::Idle);
        // Working, idle at the box, and text typed into it.
        let busy = codex(
            "• Working (12s • esc to interrupt)",
            "Ask Codex to do anything",
        );
        assert_eq!(
            codex_screen(&busy, utc(17, 0), cet).unwrap().state,
            AgentState::Working
        );
        let idle = codex("• Done: the PR is open.", "Ask Codex to do anything");
        assert_eq!(
            codex_screen(&idle, utc(17, 0), cet).unwrap().state,
            AgentState::Idle
        );
        assert_eq!(
            codex_screen(&codex(CODEX_LIMIT, "half a reply"), utc(17, 0), cet),
            None
        );
        // A reply that mentions the phrase is not the notice.
        let prose = codex("• the usage limit is per user", "");
        assert_eq!(
            codex_screen(&prose, utc(17, 0), cet).unwrap().state,
            AgentState::Idle
        );
        assert!(screen_reader("codex").is_some() && screen_reader("claude").is_none());
        // A reset on another day names its date; none at all is still the limit.
        let dated = CODEX_LIMIT.replace("9:26 PM", "Dec 4th, 2026 1:15 AM");
        let d = codex_screen(&codex(&dated, ""), utc(22, 0), cet).unwrap();
        assert_eq!(
            (d.state, d.until, d.fixed),
            (
                AgentState::Blocked,
                Some(utc(0, 15) + Duration::days(1)),
                true
            )
        );
        let later = "■ You’ve hit your usage limit. Upgrade to Pro or try again later.";
        let l = codex_screen(&codex(later, ""), utc(22, 0), cet).unwrap();
        assert_eq!((l.state, l.until), (AgentState::Blocked, None));
    }

    /// The reports in tests/fixtures/quota (#2876): three plans, three sets of windows.
    #[test]
    fn codex_reads_the_windows_of_each_kept_report() {
        let names = |log: &str| {
            let q = quota("h", log).unwrap();
            q.windows.into_iter().map(|w| w.name).collect::<Vec<_>>()
        };
        assert_eq!(
            names(include_str!("../../tests/fixtures/quota/codex-plus.jsonl")),
            ["5h", "week"]
        );
        assert_eq!(
            names(include_str!("../../tests/fixtures/quota/codex-team.jsonl")),
            ["week"]
        );
        assert_eq!(
            names(include_str!("../../tests/fixtures/quota/codex-free.jsonl")),
            ["43200m"]
        );
    }

    #[test]
    fn codex_reads_the_last_token_count() {
        let line = |payload: Value| {
            json!({ "timestamp": "2026-10-17T10:00:00Z", "type": "event_msg", "payload": payload })
                .to_string()
        };
        let limits = json!({
            "primary": { "used_percent": 45.0, "window_minutes": 300, "resets_at": 1_800_000_000 },
            "secondary": { "used_percent": 8.0, "window_minutes": 10080, "resets_at": 1_800_500_000 },
            "plan_type": "Pro",
            "rate_limit_reached_type": null,
        });
        let tail = [
            line(json!({ "type": "other" })),
            line(json!({ "type": "token_count", "rate_limits": limits })),
            line(json!({ "type": "turn_context" })),
            "not json".into(),
        ]
        .join("\n");
        let q = quota("h", &tail).unwrap();
        assert_eq!(q.kind, "codex");
        assert_eq!(q.plan.as_deref(), Some("Pro"));
        assert!(!q.exhausted);
        assert_eq!(q.read_at.to_rfc3339(), "2026-10-17T10:00:00+00:00");
        assert_eq!(
            q.windows
                .iter()
                .map(|w| (w.name.as_str(), w.used_pct as u32, w.resets_at.is_some()))
                .collect::<Vec<_>>(),
            [("5h", 45, true), ("week", 8, true)]
        );
    }

    #[test]
    fn codex_exhausted_and_window_names() {
        let line = |mins: u64, reached: Value| {
            json!({ "timestamp": "2026-10-17T10:00:00Z", "type": "event_msg", "payload": {
                "type": "token_count", "rate_limits": {
                    "primary": { "used_percent": 100, "window_minutes": mins },
                    "plan_type": "plus", "rate_limit_reached_type": reached } } })
            .to_string()
        };
        let q = quota("h", &line(1440, json!("primary"))).unwrap();
        assert_eq!(q.windows[0].name, "day");
        assert!(q.exhausted);
        let q = quota("h", &line(90, Value::Null)).unwrap();
        assert_eq!(q.windows[0].name, "90m");
        assert!(!q.exhausted);
        assert!(quota("h", "{\"type\":\"x\"}\n").is_none());
    }
}
