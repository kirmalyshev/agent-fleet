//! Why a stopped agent is stopped. The host reads the tail of its screen through herdr
//! (`agent.read`), `stuck_cause` names ONE cause from it, `check` records it as `agent.stuck`,
//! and `step` picks the single action a cause gets per episode — a `continue`, a key, a
//! handoff or a word to the lead — logged as events.

use crate::host::Counted;
use crate::mux::Mux;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Arc;

use chrono::{DateTime, Datelike, Duration, Utc};
use serde_json::json;

use crate::agent_id::agent_prefix;
use crate::event::*;
use crate::fleet_config::quota_kind;
use crate::fleet_config::{Profile, load_in};
use crate::handoff::{hand_off, host_handoff_request};
use crate::host::Host;
use crate::mux::herdr_call;
use crate::spawn::{reached_working, replacement_open};
use crate::state::{Agent, Quota, Spawn, State};
pub(crate) use crate::state::{QUOTA_WAIT, RL_DEFAULT, limited, recorded_reset, retry_in};

/// A stuck agent's cause: `detail` as the screen showed it, `until` when it lifts.
pub struct Cause {
    pub kind: StuckCause,
    pub detail: String,
    pub until: Option<DateTime<Utc>>,
}

impl Cause {
    fn simple(kind: StuckCause, detail: &str) -> Self {
        Self {
            kind,
            detail: detail.into(),
            until: None,
        }
    }
}
/// The reset of the spent window that matters to this program. agy's report carries the
/// separate Claude/GPT buckets too; they never set the deadline for a Gemini quota stop.
fn spent_reset(
    program: Option<&str>,
    quota: Option<&Quota>,
    now: DateTime<Utc>,
) -> Option<DateTime<Utc>> {
    let q = quota?;
    let spent = q
        .windows
        .iter()
        .filter(|w| w.used_pct >= 100.0)
        .filter_map(|w| w.resets_at)
        .filter(|r| *r > now);
    if program == Some("agy") {
        return q
            .windows
            .iter()
            .filter(|w| matches!(w.name.as_str(), "gemini 5h" | "gemini week"))
            .filter(|w| w.used_pct >= 100.0)
            .filter_map(|w| w.resets_at)
            .filter(|r| *r > now)
            .max();
    }
    spent.min()
}

/// The last `n` non-empty screen lines, joined for a one-line message.
fn last_n(s: &str, n: usize) -> String {
    s.lines()
        .rev()
        .filter(|l| !l.trim().is_empty())
        .take(n)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect::<Vec<_>>()
        .join(" | ")
}

/// The message waiting in a Devin input box, read off the screen: the box is the
/// rule-bounded block directly above the model footer (`… Context: …`), the message the
/// lines from `❭` on. `None` when no box can be located; `Some("")` for an empty box.
pub fn queued_text(screen: &str) -> Option<String> {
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

/// The program's own alert icons — `✱`/`▲`/`✗`/`✓`, or `[i]`/`[!]`/`[X]`/`[~]` on a
/// legacy terminal. A notice opens with one of them and then its title.
const ALERT_ICONS: [&str; 10] = ["[i]", "[!]", "[x]", "[~]", "✱", "▲", "✗", "✓", "⚠", "ℹ"];

/// `line` opens with an alert icon.
fn alert_icon(line: &str) -> bool {
    let t = line.trim_start();
    ALERT_ICONS
        .iter()
        .any(|i| t.get(..i.len()).is_some_and(|h| h.eq_ignore_ascii_case(i)))
}

/// The text past a leading alert icon — `▲ Quota exhausted` yields `Quota exhausted`;
/// a line with no icon is itself, trimmed.
fn notice_text(line: &str) -> &str {
    let t = line.trim_start();
    for icon in ALERT_ICONS {
        if t.get(..icon.len())
            .is_some_and(|h| h.eq_ignore_ascii_case(icon))
        {
            return t[icon.len()..].trim_start_matches('\u{fe0f}').trim_start();
        }
    }
    t
}

/// Which lines of `screen` are the program's own UI, by position — not by first
/// character. From the input box's top rule down (the box, the `Context:` footer, the
/// status lines under it) everything is the program's. Above it, a `⏺`/`●`/`•`/`⎿`/`│`/
/// `└`/`○`/`❯`/`❭`/`›`/`>` line opens an assistant or tool block that runs to the next
/// blank line or the box; every line inside it is the agent's prose or its tool's
/// output — a hard-wrapped line resumes at column 0 — and so is every indented line
/// (a reply paragraph, printed file contents). The exception is a line opening with an
/// alert icon: the program's notice keeps its shape wherever it sits.
pub(crate) fn chrome_lines(program: Option<&str>, screen: &str) -> Vec<bool> {
    let lines: Vec<&str> = screen.lines().collect();
    let rule = |l: &str| l.starts_with(&"─".repeat(10));
    let prompt = |l: &str| {
        let l = l.trim_start();
        l.starts_with('❭') || l.starts_with('❯') || l.starts_with('›')
    };
    // the input box: the last rule directly above a ❭/❯/› prompt line; with its top
    // scrolled off, the last rule at all still fences the footers below it
    let top = lines
        .iter()
        .enumerate()
        .rev()
        .find(|&(i, l)| rule(l) && lines.get(i + 1).is_some_and(|l| prompt(l)))
        .map(|(i, _)| i)
        .or_else(|| lines.iter().rposition(|l| rule(l)));
    let mut out = vec![true; lines.len()];
    let mut block = false;
    for (i, l) in lines.iter().enumerate() {
        if top.is_some_and(|b| i >= b) {
            break;
        }
        let t = l.trim_start();
        if t.is_empty() {
            block = false;
            continue;
        }
        if t.starts_with(['⏺', '●', '•', '⎿', '│', '└', '○', '❯', '❭', '›', '>'])
        {
            block = true;
            out[i] = false;
        } else if program.is_none_or(|p| p == "devin") && alert_icon(t) {
            // a notice keeps its shape even inside a block
        } else if block || l.starts_with(char::is_whitespace) {
            out[i] = false;
        }
    }
    out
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

/// Claude's `Context left until auto-compact: P%`.
fn claude_context_pct(line: &str) -> Option<f64> {
    let low = line.to_lowercase();
    let rest = low.split("context left until auto-compact:").nth(1)?;
    let rest = rest.trim_start();
    let digits: String = rest
        .chars()
        .take_while(|c| c.is_ascii_digit() || *c == '.')
        .collect();
    rest[digits.len()..]
        .trim_start()
        .starts_with('%')
        .then(|| digits.parse().ok())?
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

/// The line's context fullness, in the program's own anchored shape only: Devin's
/// `Context: N / M tokens (P%)` is full at ≥90%, Claude's `Context left until
/// auto-compact: P%` and Codex's `P% context left` at ≤10%.
fn context_full(program: Option<&str>, line: &str) -> bool {
    let devin = devin_context_pct(line).is_some_and(|p| p >= 90.0);
    let claude = claude_context_pct(line).is_some_and(|p| p <= 10.0);
    let codex = codex_context_pct(line).is_some_and(|p| p <= 10.0);
    match program {
        Some("devin") => devin,
        Some("claude") => claude,
        Some("codex") => codex,
        _ => devin || claude || codex,
    }
}

/// The line is the program's own rate-limit line; `Some(wait)` is the parsed retry
/// window. Devin's notices are Alert titles — a title leads its line, so a reply that
/// mentions one mid-sentence is not a notice.
fn rate_limit_on_screen(program: Option<&str>, line: &str) -> Option<Duration> {
    let wait = retry_in(line);
    if program == Some("devin") {
        let t = notice_text(line).to_lowercase();
        return (t.starts_with("rate limit") || t.starts_with("retry after") || wait.is_some())
            .then(|| wait.unwrap_or(RL_DEFAULT));
    }
    let low = line.to_lowercase();
    (low.contains("rate limit") || low.contains("retry after") || wait.is_some())
        .then(|| wait.unwrap_or(RL_DEFAULT))
}

/// The line is the program's own out-of-quota banner. For Devin — the one program
/// whose replies render as bare indented prose — the pattern is an Alert title and
/// leads its line past the icon.
fn quota_on_screen(program: Option<&str>, line: &str) -> bool {
    let low = line.to_lowercase();
    let title = notice_text(line).to_lowercase();
    let devin = ["quota exhausted", "usage limit", "usage paused"]
        .iter()
        .any(|p| title.starts_with(p));
    let other = low.contains("usage limit") || low.contains("limit reached");
    match program {
        Some("devin") => devin,
        Some("codex") => low.contains("usage limit"),
        Some(_) => other,
        None => devin || low.contains("quota exhausted") || other,
    }
}

/// The line is the program's own error banner — for Devin an Alert title leading the
/// line; its replies can quote one mid-sentence.
fn error_on_screen(program: Option<&str>, line: &str) -> bool {
    let low = line.to_lowercase();
    let generic = low.contains("something went wrong")
        || low.contains("send a message to continue")
        || low.contains("api error");
    let devin = [
        "something went wrong",
        "send a message to continue",
        "api error",
        "an internal error",
        "an unexpected error",
        "connection error",
        "response truncated",
    ]
    .iter()
    .any(|p| notice_text(line).to_lowercase().starts_with(p));
    match program {
        Some("devin") => devin,
        Some(_) => generic,
        None => devin || generic,
    }
}

/// ONE cause for a stopped agent, read off `screen_tail` — only the program's own UI
/// lines carry a signal: everything inside an assistant or tool block, a reply
/// paragraph or a printed file is the agent's prose and never does. `None` means the
/// screen names nothing the host recognizes. The result is a HINT: it may be shown to
/// the lead in a message, but it never drives an action — only the program's own
/// `agent.signal` does that.
pub fn stuck_cause(
    program: Option<&str>,
    screen_tail: &str,
    quota: Option<&Quota>,
    now: DateTime<Utc>,
) -> Option<Cause> {
    let lines: Vec<&str> = screen_tail.lines().collect();
    let chrome = chrome_lines(program, screen_tail);
    let ui = |i: usize| chrome.get(i).copied().unwrap_or(false);
    let t6 = lines.len().saturating_sub(6);
    let t14 = lines.len().saturating_sub(14);
    if lines.iter().enumerate().skip(t6).any(|(i, l)| {
        ui(i) && {
            let low = l.to_lowercase();
            low.contains("press enter to send queued")
                || (low.contains("never put") && low.contains("secret") && low.contains("anywhere"))
        }
    }) || queued_text(screen_tail).is_some_and(|t| !t.is_empty())
    {
        return Some(Cause::simple(
            StuckCause::Unsent,
            "a prompt waits in the input box",
        ));
    }
    let rl = lines
        .iter()
        .enumerate()
        .skip(t14)
        .rev()
        .find_map(|(i, l)| ui(i).then(|| rate_limit_on_screen(program, l)).flatten());
    if let Some(wait) = rl {
        return Some(Cause {
            kind: StuckCause::RateLimit,
            detail: "a rate limit is on screen".into(),
            until: Some(now + wait),
        });
    }
    // `quota` is the program saying it on screen — `agent.quota` only lends the spent
    // window's `resets_at`. An idle agent on an out-of-quota account is just idle.
    if lines
        .iter()
        .enumerate()
        .skip(t14)
        .any(|(i, l)| ui(i) && quota_on_screen(program, l))
    {
        let until = spent_reset(program, quota, now);
        return Some(Cause {
            kind: StuckCause::Quota,
            detail: "the program says its account is out of quota".into(),
            until,
        });
    }
    if let Some(line) = lines
        .iter()
        .enumerate()
        .skip(t14)
        .rev()
        .find(|(i, l)| ui(*i) && context_full(program, l))
        .map(|(_, l)| *l)
    {
        return Some(Cause {
            kind: StuckCause::ContextFull,
            detail: format!("context nearly full: {}", line.trim()),
            until: None,
        });
    }
    if let Some(line) = lines
        .iter()
        .enumerate()
        .skip(t14)
        .rev()
        .find(|(i, l)| ui(*i) && error_on_screen(program, l))
        .map(|(_, l)| *l)
    {
        return Some(Cause {
            kind: StuckCause::Error,
            detail: format!("error on screen: {}", line.trim()),
            until: None,
        });
    }
    None
}

/// Every task `id` owns is finished — it has nothing left to be stuck on.
fn task_closed(s: &State, id: &str) -> bool {
    s.tasks
        .values()
        .any(|t| t.owner_or_finisher() == Some(id) && t.state().is_terminal())
        && !s
            .tasks
            .values()
            .any(|t| t.owner_or_finisher() == Some(id) && !t.state().is_terminal())
}

/// The cause the agent's standing stop record names: a program's own signal, folded to a
/// typed `Stop` (`program` set), or for Devin, which has no hooks, the account-level quota
/// read (`agent.quota` exhausted) while it sits idle. A screen-read record (`program` unset)
/// is the check's own output, not an input — it names no cause of its own.
fn signal_cause(s: &State, id: &str, a: &Agent, now: DateTime<Utc>) -> Option<Cause> {
    match s.episodes.get(id) {
        // A record speaks for the turn it arrived in: anything older than the last
        // working stretch is a replay, not a live cause.
        Some(crate::state::Stop {
            program: Some(stop),
            ..
        }) => {
            if a.worked.is_some_and(|w| stop.since < w) {
                return None;
            }
            let with = |what: &str| match &stop.detail {
                d if !d.is_empty() => format!("{what}: {d}"),
                _ => what.to_string(),
            };
            Some(match &stop.cause {
                crate::state::EpisodeCause::Quota { until } => Cause {
                    kind: StuckCause::Quota,
                    detail: "the program reported its quota exhausted".into(),
                    until: *until,
                },
                crate::state::EpisodeCause::RateLimit { until } => Cause {
                    kind: StuckCause::RateLimit,
                    detail: with("rate limited"),
                    until: *until,
                },
                crate::state::EpisodeCause::Permission => {
                    Cause::simple(StuckCause::Permission, "a permission prompt waits")
                }
                crate::state::EpisodeCause::Question => Cause {
                    kind: StuckCause::Question,
                    detail: with("it asks the principal"),
                    until: None,
                },
                crate::state::EpisodeCause::ContextFull => Cause {
                    kind: StuckCause::ContextFull,
                    detail: with("context nearly full"),
                    until: None,
                },
                crate::state::EpisodeCause::Compacting => Cause::simple(
                    StuckCause::ContextFull,
                    "the program is compacting its context",
                ),
                crate::state::EpisodeCause::Error => Cause {
                    kind: StuckCause::Error,
                    detail: with("error"),
                    until: None,
                },
                crate::state::EpisodeCause::Account => Cause {
                    kind: StuckCause::Account,
                    detail: with("account problem"),
                    until: None,
                },
                _ => Cause {
                    kind: stop.cause.kind(),
                    detail: stop.detail.clone(),
                    until: stop.cause.until(),
                },
            })
        }
        _ => {
            // Devin reports no hooks; its quota is account-level — `agent.quota` exhausted
            // plus a stopped agent IS the structured signal. But only an episode that began
            // at or after the account ran out can be stuck on it: an agent already idle
            // (finished, waiting) when the outage started is just idle.
            if a.kind.as_deref() == Some("devin")
                && s.quotas
                    .get(&format!("{}:devin", a.host))
                    .is_some_and(|q| q.stopped_by_outage(a.since, now))
                && !task_closed(s, id)
            {
                return Some(Cause {
                    kind: StuckCause::Quota,
                    detail: "the program's account is out of quota".into(),
                    until: None,
                });
            }
            None
        }
    }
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

/// Devin's `(at 15:01 UTC)`: the reset as a clock time, from 20 h before `now` to 4 h after.
fn reset_at(line: &str, now: DateTime<Utc>) -> Option<DateTime<Utc>> {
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

/// What a program's screen says when herdr's status does not follow its notices: the state,
/// the reset, whether that reset is a clock time off the screen, and the `agent.signal` its
/// notice stands for (#310, #335).
#[derive(Debug, PartialEq)]
pub(crate) struct Screen {
    pub state: AgentState,
    pub until: Option<DateTime<Utc>>,
    pub fixed: bool,
    pub signal: &'static str,
}

/// What a limit notice on a screen says beside the limit already recorded for its agent.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum Limit {
    /// Not recorded yet.
    New,
    /// The recorded one, before its reset.
    Stands,
    /// The recorded one, past its reset: the notice is only left on the screen.
    Over,
}

impl Screen {
    /// The limit this screen of `agent` shows; `None` when it shows none.
    pub(crate) fn limit(&self, s: &State, agent: &str, now: DateTime<Utc>) -> Option<Limit> {
        if self.state != AgentState::Blocked {
            return None;
        }
        let Some(recorded) = recorded_limit(s, agent, self.signal) else {
            return Some(Limit::New);
        };
        // The same limit as recorded keeps the recorded reset; only a clock time past it, and
        // not that reset again a day on, proves a new one.
        let later = |u| u > recorded + chrono::Duration::minutes(1) && !same_reset(u, recorded);
        Some(if self.fixed && self.until.is_some_and(later) {
            Limit::New
        } else if now >= recorded {
            Limit::Over
        } else {
            Limit::Stands
        })
    }
}

/// The reset of the `signal` stop `agent`'s current episode recorded, fixed when first seen: a
/// countdown re-read each pass would move with the clock and never lift.
pub(crate) fn recorded_limit(s: &State, agent: &str, signal: &str) -> Option<DateTime<Utc>> {
    let kind = match signal {
        "rate_limit" => StuckCause::RateLimit,
        _ => StuckCause::Quota,
    };
    let worked = s.agents.get(agent).and_then(|a| a.worked);
    s.episodes
        .get(agent)
        .and_then(|e| e.program.as_ref())
        .filter(|g| g.cause.kind() == kind && worked.is_none_or(|w| g.since >= w))
        .map(recorded_reset)
}

/// Whether `screen` shows `agent` at a usage or rate limit that still stands: nothing typed
/// there is answered.
pub(crate) fn at_limit(s: &State, agent: &str, screen: &str, now: DateTime<Utc>) -> bool {
    s.agents
        .get(agent)
        .and_then(|a| screen_reader(a.kind.as_deref()?))
        .and_then(|read| read(screen, now, *chrono::Local::now().offset()))
        .and_then(|screen| screen.limit(s, agent, now))
        .is_some_and(|l| l != Limit::Over)
}

/// A program's screen classifier, for the programs herdr calls `done`/`working` while their own
/// notice holds them: Devin at a rate limit, Codex at its usage limit. `tz` is the host's
/// local offset, the zone a screen's wall-clock times are in.
pub(crate) type ScreenReader = fn(&str, DateTime<Utc>, chrono::FixedOffset) -> Option<Screen>;

/// The classifier for `kind`, if it has one.
pub(crate) fn screen_reader(kind: &str) -> Option<ScreenReader> {
    match kind {
        "devin" => Some(|t, now, _| {
            devin_screen(t, now).map(|(state, until, fixed)| Screen {
                state,
                until,
                fixed,
                signal: "rate_limit",
            })
        }),
        "codex" => Some(codex_screen),
        _ => None,
    }
}

/// A Codex screen: its usage-limit notice (`■ You've hit your usage limit. … try again at
/// 9:26 PM.`) as the last block above an empty input box is `Blocked` on quota until the
/// local clock time it names; past it, or with anything else above the box, `Idle`; the
/// working line (`esc to interrupt`) is `Working`. `None`: no box found, or text typed in it.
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
    let above: Vec<&str> = lines[..top]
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

/// `until` re-read off a screen names the recorded reset `r` again: the same minute, or that
/// minute a whole number of days away (a bare clock time left on screen past its reset reads
/// as tomorrow's).
pub(crate) fn same_reset(until: DateTime<Utc>, r: DateTime<Utc>) -> bool {
    let off = (until - r).num_minutes().rem_euclid(24 * 60);
    off <= 1 || off >= 24 * 60 - 1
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

/// The cause for a stopped agent: an intentional hold first, then herdr's `blocked` (a
/// permission or trust prompt) and a legitimate resource wait, then the program's own
/// signal, and `waiting` once the agent has worked, `unknown` before that.
pub fn cause_of(s: &State, id: &str, a: &Agent, detected: Option<Cause>) -> Cause {
    if let Some(detail) = crate::doctor::held(s, id) {
        return Cause {
            kind: StuckCause::Held,
            detail,
            until: None,
        };
    }
    // A failed login outranks a prompt on screen and a resource wait: its ACCOUNT tell is the
    // one notice such an agent gets (#460).
    if let Some(
        c @ Cause {
            kind: StuckCause::Account,
            ..
        },
    ) = detected
    {
        return c;
    }
    // A limit blocks too: Devin's rate-limit notice and Codex's usage-limit notice make their
    // host record `blocked` (#310, #335).
    if a.state == AgentState::Blocked
        && detected
            .as_ref()
            .is_none_or(|c| !matches!(c.kind, StuckCause::RateLimit | StuckCause::Quota))
    {
        return Cause::simple(StuckCause::Permission, "a permission or trust prompt waits");
    }
    if let Some((detail, _, _)) = crate::doctor::resource_wait(s, a) {
        return Cause {
            kind: StuckCause::Resource,
            detail,
            until: None,
        };
    }
    detected.unwrap_or_else(|| {
        if matches!(a.state, AgentState::Idle | AgentState::Done) && a.worked.is_some() {
            Cause::simple(StuckCause::Waiting, "idle, nothing blocking on screen")
        } else {
            Cause::simple(StuckCause::Unknown, "no known cause on screen")
        }
    })
}

// ---------- the action, once per episode ----------

/// The `(session, state start)` an episode is once-per: another `agent.up` or another state
/// (a deaf agent's: another unread tell) is a new episode and re-earns the acts.
#[derive(Debug, Clone, PartialEq)]
pub struct EpisodeId {
    session: String,
    since: i64,
}

/// A stopped agent's once-per-episode action state, one per `Seen.episodes` row. `step` moves `Seen` to `Acting` when a
/// cause earns its act; `resolve` moves `Acting` to `Acted` when the write lands or `Failed`
/// when it does not (or had nobody to send to). `Failed` retries the act once on a later
/// pass, then tells the lead of the failure once. Any state/cause/session change is a new
/// episode (`for_cause`); an agent that works or goes down loses the row (`Seen.episodes`).
#[derive(Debug, Default)]
pub enum Episode {
    #[default]
    Clear,
    /// The cause stands; its act is not yet due or did not apply.
    Seen { id: EpisodeId, cause: StuckCause },
    /// An act was chosen and is in flight — `resolve` finishes the move.
    Acting {
        id: EpisodeId,
        cause: StuckCause,
        told: bool,
        continued: bool,
        retried: bool,
        /// A `continue` is what failed, so giving up gives up on it.
        stuck_continue: bool,
    },
    /// Its acts landed: `told` — a tell or a handoff went; `continued` — a rate limit's
    /// `continue` went (only a RateLimit episode ever sets it).
    Acted {
        id: EpisodeId,
        cause: StuckCause,
        told: bool,
        continued: bool,
    },
    /// The chosen act failed; `retried` marks the one retry already spent.
    Failed {
        id: EpisodeId,
        cause: StuckCause,
        told: bool,
        continued: bool,
        retried: bool,
        stuck_continue: bool,
    },
}

impl Episode {
    /// (Re)opens the episode `(a.session, start)` for `kind`: a different id or cause
    /// resets it `Seen`; the standing state of the same one is kept.
    fn for_cause(&mut self, a: &Agent, start: DateTime<Utc>, kind: StuckCause) -> &mut Self {
        let id = EpisodeId {
            session: a.session.clone(),
            since: start.timestamp(),
        };
        let same = match self {
            Self::Seen { id: i, cause: c }
            | Self::Acting {
                id: i, cause: c, ..
            }
            | Self::Acted {
                id: i, cause: c, ..
            }
            | Self::Failed {
                id: i, cause: c, ..
            } => *i == id && *c == kind,
            Self::Clear => false,
        };
        if !same {
            *self = Self::Seen { id, cause: kind };
        }
        self
    }

    /// Its tell or handoff already landed.
    fn told(&self) -> bool {
        matches!(
            self,
            Self::Acting { told: true, .. } | Self::Acted { told: true, .. }
        )
    }

    /// Move the standing state to `Acting` — the act `run` is about to attempt. `told`,
    /// `continued` and the retry budget carry over from whatever stands.
    fn begin(&mut self, cause: StuckCause) {
        let (id, told, continued, retried, stuck_continue) = match self {
            Self::Seen { id, .. } => (id.clone(), false, false, false, false),
            Self::Acting {
                id,
                told,
                continued,
                retried,
                stuck_continue,
                ..
            } => (id.clone(), *told, *continued, *retried, *stuck_continue),
            Self::Acted {
                id,
                told,
                continued,
                ..
            } => (id.clone(), *told, *continued, false, false),
            // Retrying a failure spends the budget: this attempt is the retry.
            Self::Failed {
                id,
                told,
                continued,
                stuck_continue,
                ..
            } => (id.clone(), *told, *continued, true, *stuck_continue),
            Self::Clear => return,
        };
        *self = Self::Acting {
            id,
            cause,
            told,
            continued,
            retried,
            stuck_continue,
        };
    }

    /// `run`'s outcome moves `Acting` on: the episode has acted, or the act `Failed` and
    /// earns one retry.
    fn resolve(&mut self, act: &Act, ok: bool) {
        let Self::Acting {
            id,
            cause,
            told,
            continued,
            retried,
            stuck_continue,
        } = self
        else {
            return;
        };
        *self = if ok {
            Self::Acted {
                id: id.clone(),
                cause: *cause,
                told: *told || matches!(act, Act::Tell { .. } | Act::Handoff { .. }),
                continued: *continued || matches!(act, Act::Continue),
            }
        } else {
            Self::Failed {
                id: id.clone(),
                cause: *cause,
                told: *told,
                continued: *continued,
                retried: *retried,
                stuck_continue: *stuck_continue || matches!(act, Act::Continue),
            }
        };
    }

    /// No act could be built at all — nobody to tell — so the act is owed; a retry already
    /// spent stays spent.
    fn fail(&mut self) {
        let (id, cause, told, continued, retried, stuck_continue) = match self {
            Self::Seen { id, cause } => (id.clone(), *cause, false, false, false, false),
            Self::Acting {
                id,
                cause,
                told,
                continued,
                retried,
                stuck_continue,
            }
            | Self::Failed {
                id,
                cause,
                told,
                continued,
                retried,
                stuck_continue,
            } => (
                id.clone(),
                *cause,
                *told,
                *continued,
                *retried,
                *stuck_continue,
            ),
            Self::Acted { .. } | Self::Clear => return,
        };
        *self = Self::Failed {
            id,
            cause,
            told,
            continued,
            retried,
            stuck_continue,
        };
    }
}

/// What the host does for a cause; every variant lands in the log as an event or a key.
/// Only a structured signal ever earns one: `continue` for a rate limit, a handoff for
/// quota far out. Everything else is a tell to the lead.
pub enum Act {
    /// `continue` once, as a doorbell to the agent itself.
    Continue,
    /// A `msg.sent` to the lead (`to`), `kind` the cause's name.
    Tell {
        to: String,
        kind: String,
        text: String,
    },
    /// Hand the agent's work to profile `to` (a `spawn.requested` with `replaces`).
    Handoff { to: String, extra: String },
}

fn tell(s: &State, id: &str, kind: StuckCause, text: String) -> Option<Act> {
    // A lead outside the fleet tree is never rung on the fleet's own initiative.
    let to = crate::doctor::escalate(s, id)
        .filter(|l| s.in_tree(l))
        .or_else(|| s.coordinator())?;
    Some(Act::Tell {
        to: to.to_string(),
        kind: kind.name().to_uppercase(),
        text,
    })
}

/// The facts `step` reads for one pass: the agent, the screen hint text for the message, and
/// the caller's lookups — `handoff` is the vetted `on_quota` profile a `quota` cause may be
/// handed to.
pub struct Ctx<'a> {
    pub s: &'a State,
    pub id: &'a str,
    pub a: &'a Agent,
    pub hint: &'a str,
    pub now: DateTime<Utc>,
    pub handoff: Option<&'a str>,
}

/// The one action a cause earns this pass, or `None`. `Seen` (and a retrying `Failed`)
/// move to `Acting` when the cause's act is chosen; `Acted` refuses; a spent `Failed` earns
/// one tell of the failure itself. An act that cannot be built — nobody to tell — `fail`s
/// the episode without `Acting`. The caller `resolve`s `Acting` by `run`'s outcome.
pub fn step(c: &Ctx, cause: &Cause, ep: &mut Episode) -> Option<Act> {
    let (s, id, a, now) = (c.s, c.id, c.a, c.now);
    let (told, continued) = match ep {
        Episode::Clear => return None,
        Episode::Seen { .. } => (false, false),
        // An act still in flight is not re-chosen: `resolve` first, then the pass decides.
        Episode::Acting { .. } => return None,
        Episode::Acted {
            told, continued, ..
        }
        | Episode::Failed {
            told,
            continued,
            retried: false,
            ..
        } => (*told, *continued),
        // The act failed twice: the lead hears of the failure once, then the episode ends.
        Episode::Failed { retried: true, .. } => {
            let mut act = tell(
                s,
                id,
                cause.kind,
                format!(
                    "{}: the {} act failed twice",
                    crate::agent_id::short(id),
                    cause.kind.name()
                ),
            );
            // Its own kind: the log dedupe would take the cause's earlier tell for it.
            if let Some(Act::Tell { kind, .. }) = &mut act {
                kind.push_str("_FAILED");
            }
            ep.begin(cause.kind);
            // Once the lead heard that the `continue` failed, it is not attempted again; a
            // failed tell leaves the `continue` still to come.
            if let Episode::Acting {
                continued,
                stuck_continue: true,
                ..
            } = ep
                && act.is_some()
            {
                *continued = true;
            }
            return act;
        }
    };
    let act = match cause.kind {
        StuckCause::Quota => {
            if told {
                None
            } else {
                // Only a KNOWN far reset earns the handoff; an unknown reset is told, not moved. codex's
                // model-switch picker (#385) holds the agent until someone answers it: handed off too.
                let picker = cause.detail == crate::screens::SWITCH_PICKER_CAUSE;
                let broke = cause.detail == NO_CREDIT;
                let far = picker || broke || cause.until.is_some_and(|u| u - now > QUOTA_WAIT);
                let until = cause
                    .until
                    .map(|u| crate::ui::at(now, u))
                    .unwrap_or_else(|| "an unknown time".into());
                if far && c.handoff.is_some() {
                    Some(Act::Handoff {
                        to: c.handoff?.to_string(),
                        extra: if broke {
                            NO_CREDIT.to_string()
                        } else {
                            format!(
                                "out of {} quota until {until}",
                                a.kind.as_deref().unwrap_or("its program's")
                            )
                        },
                    })
                } else {
                    let text = if broke {
                        format!(
                            "{}: {NO_CREDIT} (no on_quota fallback took it)",
                            crate::agent_id::short(id)
                        )
                    } else if picker {
                        // A usage-limit notice above the picker names the reset (#393); the picker alone
                        // shows before the limit.
                        let reset = cause
                            .until
                            .map(|_| format!(", out of quota until {until}"))
                            .unwrap_or_default();
                        format!(
                            "{}: {}{reset} (no on_quota fallback)",
                            crate::agent_id::short(id),
                            cause.detail
                        )
                    } else {
                        format!(
                            "{} is out of quota until {until}",
                            crate::agent_id::short(id)
                        )
                    };
                    tell_or_fail(s, id, cause.kind, text, ep)
                }
            }
        }
        StuckCause::RateLimit => {
            // The lead hears once per episode when it lifts; the agent is not lost.
            if !told && let Some(u) = cause.until.filter(|u| now < *u) {
                tell_or_fail(
                    s,
                    id,
                    cause.kind,
                    format!(
                        "{} is rate limited until {}; its tells wait and it is told to continue then",
                        crate::agent_id::short(id),
                        crate::ui::at(now, u)
                    ),
                    ep,
                )
            } else if !continued && cause.until.is_none_or(|u| now >= u) {
                Some(Act::Continue)
            } else {
                None
            }
        }
        StuckCause::Resource => {
            if told {
                None
            } else {
                let (_, since, eta) = crate::doctor::resource_wait(s, a)?;
                // the wait is overdue once it beats 2× the holder's stated ETA or 60 min
                let waited = now - since;
                if waited > Duration::minutes(60) || eta.is_some_and(|e| waited > e * 2) {
                    tell_or_fail(
                        s,
                        id,
                        cause.kind,
                        format!("{} {}", crate::agent_id::short(id), cause.detail),
                        ep,
                    )
                } else {
                    None
                }
            }
        }
        // A held task and a resource wait are silent; `permission`, `waiting` and `unknown`
        // are covered by the HUNG/STALLED push, which already names the cause. An account
        // stop is one login's outage: `account_notices` names every agent it stopped in one
        // notice per host and outage (#460).
        StuckCause::Held
        | StuckCause::Permission
        | StuckCause::Waiting
        | StuckCause::Unknown
        | StuckCause::Account => None,
        // question, context_full, error, unsent: one tell to the lead per episode.
        _ if told => None,
        _ => tell_or_fail(
            s,
            id,
            cause.kind,
            format!("{}: {}{}", crate::agent_id::short(id), cause.detail, c.hint),
            ep,
        ),
    };
    if let Some(act) = act {
        ep.begin(cause.kind);
        return Some(act);
    }
    None
}

/// `tell`, and when nobody can be told the episode `fail`s — the act is owed and will be
/// retried rather than silently skipped.
fn tell_or_fail(
    s: &State,
    id: &str,
    kind: StuckCause,
    text: String,
    ep: &mut Episode,
) -> Option<Act> {
    let act = tell(s, id, kind, text);
    if act.is_none() {
        ep.fail();
    }
    act
}

// ---------- the host side ----------

/// Each agent's per-episode stuck-act state.
#[derive(Default)]
pub struct Seen {
    pub episodes: HashMap<String, Episode>,
}

/// The agent's visible screen, read in its pane (this host's record of it, else the hub's);
/// `None` when herdr cannot read it or no pane is known.
pub(crate) async fn screen(host: &Host, s: &State, id: &str) -> Option<String> {
    let pane = host
        .pane_of(id)
        .or_else(|| s.agents.get(id)?.pane.clone())?;
    screen_of(host, &pane).await
}

/// What `HostStats.recent` says of a failed `agent.read`.
const SCREEN_UNREAD: &str = "The screen of this pane could not be read.";

/// As `screen`, for a herdr target: a pane id names one agent, a short name may be missing or
/// shared. herdr answers `{type, read: {text, …}}`, as `pane.read` does (#393).
/// A failed read counts as a herdr error; a reply without `read.text` is logged once, since
/// every screen check would then go blind without a word.
pub(crate) async fn screen_of(host: &Host, target: &str) -> Option<String> {
    let got = read_visible(&host.cfg.mux, target).await;
    let text = got
        .as_ref()
        .ok()
        .and_then(|v| v["read"]["text"].as_str())
        .map(str::to_string);
    if text.is_some() {
        host.answered(&host.subject_of(target), SCREEN_UNREAD);
    } else {
        host.failed(Counted::Herdr, host.subject_of(target), SCREEN_UNREAD);
        if let Ok(v) = &got {
            static SHAPE: std::sync::Once = std::sync::Once::new();
            SHAPE.call_once(|| {
                eprintln!(
                    "agent-fleet host: agent.read {target}: no read.text in herdr's reply {v}"
                )
            });
        }
    }
    text
}

/// herdr's `agent.read` of `target`'s visible screen, ANSI stripped; the text is `read.text`.
pub(crate) async fn read_visible(sock: &Mux, target: &str) -> anyhow::Result<serde_json::Value> {
    herdr_call(
        sock,
        "agent.read",
        json!({ "target": target, "source": "visible", "strip_ansi": true }),
    )
    .await
}

/// Whether a claude footer says a background shell is still running (`· 1 shell still
/// running`, `· 2 shells still running`): the agent is waiting on its own job, not idle.
/// Only the program's own lines count, so prose quoting the phrase does not.
pub(crate) fn background_shell(screen: &str) -> bool {
    let chrome = chrome_lines(Some("claude"), screen);
    screen.lines().zip(chrome).any(|(l, c)| {
        c && l
            .split_whitespace()
            .collect::<Vec<_>>()
            .windows(4)
            .any(|w| {
                w[0].parse::<u32>().is_ok_and(|n| n > 0)
                    && ["shell", "shells"].contains(&w[1])
                    && w[2] == "still"
                    && w[3] == "running"
            })
    })
}

/// Whether the bottom of `screen` shows a selection dialog (a permission prompt, an
/// `AskUserQuestion` menu, a plan approval): an Enter typed there would pick an option on
/// the agent's behalf. Only the last lines count, so prose higher up cannot trip it.
pub(crate) fn dialog_open(screen: &str) -> bool {
    // Only what prose cannot produce counts (#825): the program's footer at the start of a line
    // (maybe behind a box border), or its cursor on a numbered option (any one: it moves). The
    // cursor is the last `❯`/`›` line: a past prompt has the program's input line below it.
    let tail: Vec<&str> = screen
        .lines()
        .rev()
        .take(25)
        .map(|l| l.trim_start_matches([' ', '│', '┃']))
        .collect();
    let footer = tail
        .iter()
        .any(|t| t.starts_with("Enter to select") || t.starts_with("Esc to cancel"));
    let cursor = tail
        .iter()
        .find_map(|t| t.strip_prefix(['❯', '›']))
        .is_some_and(|rest| {
            let rest = rest.trim_start();
            let n = rest.len() - rest.trim_start_matches(|c: char| c.is_ascii_digit()).len();
            n > 0 && rest[n..].starts_with(['.', ')'])
        });
    footer || cursor
}

/// The agy log scanner's memory: bytes already read per agent, and when a quota signal was last
/// published for it. The byte offsets are in-memory on purpose: a truncated file rewinds them,
/// and a host restart may reread an old line only when its own reset arithmetic still says the
/// outage is live.
#[derive(Default)]
pub struct AgyLogs {
    offsets: HashMap<String, u64>,
    reported: HashMap<String, DateTime<Utc>>,
}

/// The local timestamp a klog line opens with (`E1128 07:12:19.834909`): month-day, time and
/// microseconds, no year. The year is the current one unless that puts the line more than a day
/// in the future (the New Year's Eve case). agy writes in the machine's local zone.
fn agy_line_time(line: &str, now: DateTime<Utc>) -> Option<DateTime<Utc>> {
    let mut parts = line.split_whitespace();
    let day = parts.next()?;
    let clock = parts.next()?;
    let b = day.as_bytes();
    if b.len() != 5 || !matches!(b[0], b'E' | b'W' | b'I' | b'F') {
        return None;
    }
    let month = day.get(1..3)?.parse().ok()?;
    let dom = day.get(3..5)?.parse().ok()?;
    let (hms, frac) = clock.split_once('.').unwrap_or((clock, "0"));
    let mut units = hms.split(':');
    let hour = units.next()?.parse().ok()?;
    let minute = units.next()?.parse().ok()?;
    let second = units.next()?.parse().ok()?;
    if units.next().is_some() {
        return None;
    }
    let mut micro = frac.chars().take(6).collect::<String>();
    while micro.len() < 6 {
        micro.push('0');
    }
    let micro: u32 = micro.parse().ok()?;
    let at = |year: i32| {
        chrono::NaiveDate::from_ymd_opt(year, month, dom)?
            .and_hms_micro_opt(hour, minute, second, micro)?
            .and_local_timezone(chrono::Local)
            .single()
            .map(|t| t.to_utc())
    };
    let first = at(now.with_timezone(&chrono::Local).year())?;
    if first <= now + Duration::days(1) {
        Some(first)
    } else {
        at(now.with_timezone(&chrono::Local).year() - 1)
    }
}

fn agy_quota_line(line: &str) -> Option<&str> {
    let needle = b"individual quota reached";
    let at = line
        .as_bytes()
        .windows(needle.len())
        .position(|w| w.eq_ignore_ascii_case(needle))?;
    line.get(at..).map(str::trim)
}

/// The quota row a live `Individual quota reached` line proves: the shared Gemini 5-hour bucket
/// is spent until the reset the line named. The other buckets keep the probe's last numbers.
fn agy_capped_quota(
    state: &State,
    host: &str,
    until: Option<DateTime<Utc>>,
    read_at: DateTime<Utc>,
) -> AgentQuota {
    let key = format!("{host}:agy");
    let old = state.quotas.get(&key);
    let mut windows = old.map(|q| q.windows.clone()).unwrap_or_default();
    match windows.iter_mut().find(|w| w.name == "gemini 5h") {
        Some(w) => {
            w.used_pct = 100.0;
            if until.is_some() {
                w.resets_at = until;
            }
        }
        None => windows.push(QuotaWindow {
            name: "gemini 5h".into(),
            used_pct: 100.0,
            resets_at: until,
        }),
    }
    AgentQuota {
        host: host.into(),
        kind: "agy".into(),
        windows,
        plan: old.and_then(|q| q.plan.clone()),
        exhausted: true,
        read_at,
    }
}

/// agy has no harness hooks, but its `--log-file` is the program's own structured output. Read
/// only bytes appended since the last pass; a line saying `Individual quota reached` becomes the
/// same `quota` signal a hook would write, and `stuck` acts on it in this loop's next step.
pub async fn agy_logs(host: &Host, state: &State, logs: &mut AgyLogs) {
    use std::io::{Read, Seek, SeekFrom};
    let now = Utc::now();
    logs.offsets.retain(|id, _| state.agents.contains_key(id));
    logs.reported.retain(|id, _| state.agents.contains_key(id));
    for (id, a) in &state.agents {
        if a.host != host.cfg.host || a.kind.as_deref() != Some("agy") {
            continue;
        }
        let path = crate::host::agy_log_path(&host.cfg.data_dir, crate::agent_id::short(id));
        let Ok(mut file) = std::fs::File::open(&path) else {
            continue;
        };
        let Ok(len) = file.metadata().map(|m| m.len()) else {
            continue;
        };
        let previous = logs.offsets.get(id).copied().unwrap_or(0);
        // A file shorter than the remembered offset was truncated and is being written from
        // byte zero again; clamping to its new end would skip exactly the lines written since.
        let offset = if previous > len { 0 } else { previous };
        if offset == len {
            continue;
        }
        if file.seek(SeekFrom::Start(offset)).is_err() {
            continue;
        }
        let mut bytes = Vec::new();
        if file.read_to_end(&mut bytes).is_err() {
            continue;
        }
        // Only complete lines are evidence: a final line still being written keeps its bytes for
        // the next pass, when the reset duration it ends with may have arrived.
        let complete = if bytes.last() == Some(&b'\n') {
            bytes.len()
        } else {
            match bytes.iter().rposition(|b| *b == b'\n') {
                Some(p) => p + 1,
                None => continue,
            }
        };
        let next_offset = offset + complete as u64;
        // Repeated executor retries can print the line every few seconds. One signal per ten
        // minutes is enough; a newer `prompt`/`turn_end` does not exist for agy.
        let deduped = logs
            .reported
            .get(id)
            .is_some_and(|at| now - *at < Duration::minutes(10));
        let mut consumed = true;
        if !deduped {
            let text = String::from_utf8_lossy(&bytes[..complete]);
            for line in text.lines() {
                let Some(detail) = agy_quota_line(line) else {
                    continue;
                };
                let at = agy_line_time(line, now).unwrap_or(now);
                let wait = retry_in(detail);
                // A reread after a restart is evidence only while the outage it names still lives.
                // A line that names no reset is evidence only fresh: it may be a retry of a stop
                // the fleet already handled.
                let live = wait.is_some_and(|wait| at + wait > now)
                    || (wait.is_none() && now - at <= Duration::minutes(10));
                if !live {
                    continue;
                }
                let detail: String = detail.chars().take(240).collect();
                if self_publish_signal(host, id, &detail).await {
                    logs.reported.insert(id.clone(), now);
                    // The account-level row follows the line at once: a spawn in the minutes before
                    // the next `/usage` probe must not read the pre-cap remainder as headroom.
                    let until = wait.map(|wait| at + wait);
                    let quota = agy_capped_quota(state, &a.host, until, now);
                    host.publish(host.presence(Known::AgentQuota(quota))).await;
                } else {
                    // A signal that never reached the log must not be consumed with the bytes:
                    // the next pass rereads them and tries the publish again.
                    consumed = false;
                }
                break;
            }
        }
        if consumed {
            logs.offsets.insert(id.clone(), next_offset);
        }
    }
}

/// What `devin_logs` remembers between passes: the bytes read of each (agent, pid) log, and the
/// reset already reported per agent.
#[derive(Default)]
pub struct DevinLogs {
    offsets: HashMap<(String, u32), u64>,
    reported: HashMap<String, DateTime<Utc>>,
}

/// The reset a devin log line proves, when it is the CLI's own `ACP: agent error` about the
/// free model's rate limit, written at or after `since` and not yet over at `now`. The line
/// opens with an RFC 3339 time; its `(at HH:MM UTC)` is the reset, else its `reset in N minutes`.
fn devin_log_reset(line: &str, since: DateTime<Utc>, now: DateTime<Utc>) -> Option<DateTime<Utc>> {
    if !line.contains("ACP: agent error") || !line.to_lowercase().contains("rate limit") {
        return None;
    }
    let at: DateTime<Utc> = line.split_whitespace().next()?.parse().ok()?;
    if at < since {
        return None;
    }
    let until = reset_at(line, at).or_else(|| retry_in(line).map(|w| at + w))?;
    (until > now).then_some(until)
}

/// The log of devin process `pid` in `dir`: its `devin_<start>_<pid>.log`, found by the pid alone.
fn devin_log_of(dir: &std::path::Path, pid: u32) -> Option<std::path::PathBuf> {
    let tail = format!("_{pid}.log");
    std::fs::read_dir(dir)
        .ok()?
        .flatten()
        .map(|e| e.path())
        .find(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.starts_with("devin_") && n.ends_with(&tail))
        })
}

/// A devin whose model rate limit is only in the CLI's log (the notice is not on its screen)
/// still stops every prompt. Read the new bytes of the log of each `devin` process under the
/// agent's pane, by pid and no other attribution, and publish the `rate_limit` signal the screen
/// path publishes, so `quota_block_reason` holds every devin on the host until the reset (#1045).
pub async fn devin_logs(host: &Host, state: &State, logs: &mut DevinLogs) {
    use std::io::{Read, Seek, SeekFrom};
    let Some(dir) = crate::quota::devin_logs() else {
        return;
    };
    let devins: Vec<(&String, &Agent)> = state
        .agents
        .iter()
        .filter(|(_, a)| a.host == host.cfg.host && a.kind.as_deref() == Some("devin"))
        .collect();
    if devins.is_empty() {
        return;
    }
    let Ok(shells) = host.pane_shells().await else {
        return;
    };
    let procs = crate::scan::Procs::read();
    let now = Utc::now();
    logs.offsets
        .retain(|(id, _), _| state.agents.contains_key(id));
    logs.reported.retain(|id, _| state.agents.contains_key(id));
    for (id, a) in devins {
        let Some((_, shell)) = shells.iter().find(|(agent, _)| agent == id) else {
            continue;
        };
        for pid in procs
            .tree(*shell)
            .into_iter()
            .filter(|p| procs.0.get(p).is_some_and(|p| p.name == "devin"))
        {
            let Some(mut file) = devin_log_of(&dir, pid).and_then(|p| std::fs::File::open(p).ok())
            else {
                continue;
            };
            let Ok(len) = file.metadata().map(|m| m.len()) else {
                continue;
            };
            // A first sight reads the last 256 KiB: a limit older than that is long over.
            let key = (id.clone(), pid);
            let from = logs
                .offsets
                .get(&key)
                .copied()
                .filter(|o| *o <= len)
                .unwrap_or(len.saturating_sub(256 * 1024));
            let mut bytes = Vec::new();
            if file.seek(SeekFrom::Start(from)).is_err() || file.read_to_end(&mut bytes).is_err() {
                continue;
            }
            // Only complete lines count; a half-written one is read again next pass.
            let Some(end) = bytes.iter().rposition(|b| *b == b'\n').map(|p| p + 1) else {
                continue;
            };
            let until = String::from_utf8_lossy(&bytes[..end])
                .lines()
                .filter_map(|l| devin_log_reset(l, a.since, now))
                .max();
            let mut consumed = true;
            if let Some(until) = until
                && logs
                    .reported
                    .get(id)
                    .is_none_or(|r| until > *r + Duration::minutes(1))
            {
                let mins = ((until - now).num_seconds() + 59) / 60;
                let detail = format!(
                    "rate limit resets in {mins} minutes (at {} UTC)",
                    until.format("%H:%M")
                );
                let sent = host
                    .publish(host.presence(Known::AgentSignal(AgentSignal {
                        agent: id.clone(),
                        program: "devin".into(),
                        signal: "rate_limit".into(),
                        detail: Some(detail),
                    })))
                    .await;
                if sent {
                    logs.reported.insert(id.clone(), until);
                } else {
                    consumed = false;
                }
            }
            if consumed {
                logs.offsets.insert(key, from + end as u64);
            }
        }
    }
}

async fn self_publish_signal(host: &Host, id: &str, detail: &str) -> bool {
    host.publish(host.presence(Known::AgentSignal(AgentSignal {
        agent: id.to_string(),
        program: "agy".into(),
        signal: "quota".into(),
        detail: Some(detail.to_string()),
    })))
    .await
}

/// `minute` precision is enough for `until`: a countdown re-parses to the same instant.
fn minute(t: Option<DateTime<Utc>>) -> Option<i64> {
    t.map(|t| t.timestamp() / 60)
}

/// The quota-account key an agent is read under. Only a spawned agent's profile says which one
/// (`quota_kind`); anything else is its program's stock account. A
/// fleet.toml that changed under the agent cannot rewrite history, so a missing or mismatched
/// profile falls back.
fn agent_quota_kind(host: &Host, s: &State, id: &str, program: &str) -> String {
    let account = (|| {
        let sp = s.spawn_of(id)?;
        let checkout = host.cfg.checkouts_now().ok()?.remove(&sp.request.repo)?;
        let (cfg, _) =
            crate::fleet_config::load_in(&checkout, host.cfg.config_dir.as_deref()).ok()?;
        let prof = cfg.profiles.get(&sp.request.profile)?;
        (prof.kind == program).then(|| crate::fleet_config::quota_kind(prof))
    })();
    account.unwrap_or_else(|| program.to_string())
}

/// The cause of an agent whose API key has nothing left: no reset is known.
const NO_CREDIT: &str = "the API key is out of credit";

/// How long after it stopped an agent's account may still be read as out: the balance is asked
/// for every few minutes, not at the stop.
const BALANCE_LAG: Duration = Duration::minutes(6);

/// Whether `id`'s last turn was refused for payment. Claude Code names OpenRouter's 402 no kind
/// of its own (`error: "unknown"`), so its message is what tells.
fn refused_payment(s: &State, id: &str) -> bool {
    s.episodes
        .get(id)
        .and_then(|e| e.program.as_ref())
        .is_some_and(|p| p.detail.contains("API Error: 402"))
}

/// The `on_quota` profile `id` may be handed to, when this host can use it: never a profile
/// whose quota account is the agent's own — a haiku shares the stock claude account, so a
/// claude agent is never handed to it here — one pinned to another host (the worktree cannot
/// move), or one spawn routing refuses for quota or login. `None` while a replacement is open.
pub fn on_quota(host: &Host, s: &State, id: &str, now: DateTime<Utc>) -> Option<String> {
    if crate::spawn::replacement_open(s, id) {
        return None;
    }
    // A handoff closes the pane: never one a person opened (#1382).
    let sp = s.spawn_of(id).filter(|sp| !sp.adopted)?;
    if !crate::handoff::may_request(&sp.handoff, crate::handoff::Why::Quota) {
        return None;
    }
    let checkout = host.cfg.checkouts_now().ok()?.remove(&sp.request.repo)?;
    let (cfg, _) = crate::fleet_config::load_in(&checkout, host.cfg.config_dir.as_deref()).ok()?;
    let prof = cfg.profiles.get(&sp.request.profile)?;
    let to = prof.on_quota.as_deref()?;
    let target = cfg.profiles.get(to)?;
    if crate::fleet_config::quota_kind(target) == crate::fleet_config::quota_kind(prof)
        || target
            .host
            .as_ref()
            .is_some_and(|pin| pin != &host.cfg.host)
        || crate::spawn::quota_block_reason(
            s,
            &host.cfg.host,
            &crate::fleet_config::quota_kind(target),
            now,
        )
        .is_some()
    {
        return None;
    }
    Some(to.to_string())
}

/// Whether `check` reads why `id` is stopped: idle or blocked, deaf to a tell, hung mid-turn,
/// or stopped on its account whatever herdr shows (a claude pane sits `done` and has no screen
/// reader; its ACCOUNT tell is the one notice it gets, #460).
fn eligible(s: &State, id: &str, a: &Agent, deaf: bool, now: DateTime<Utc>) -> bool {
    matches!(a.state, AgentState::Idle | AgentState::Blocked)
        || s.stopped_on_account(id)
        || deaf
        || (a.state == AgentState::Working && crate::doctor::hung(s, id, a, now).is_some())
}

/// Read the agent's screen, record `agent.stuck` when the cause appears or changes (and
/// once with none when it works again), and run the cause's once-per-episode action.
/// Returns the cause for the caller's report — `None` when the agent is not stuck.
#[allow(clippy::too_many_arguments)]
pub async fn check(
    host: &Arc<Host>,
    s: &State,
    events: &[Event],
    eps: &mut HashMap<String, Episode>,
    id: &str,
    a: &Agent,
    now: DateTime<Utc>,
) -> Option<(Cause, String)> {
    // A restart's shell says nothing about the agent.
    if a.pane.as_deref().is_some_and(|p| host.restart_holds(p)) {
        return None;
    }
    let stall = Duration::minutes(host.cfg.stall_min as i64);
    let deaf = crate::doctor::deaf(s, id, a, now, stall);
    // The stretch's start: the unread tell's send for a deaf agent, else its state's own.
    let start = deaf.as_ref().map_or(a.since, |(t, _)| *t);
    let eligible = eligible(s, id, a, deaf.is_some(), now);
    // herdr reports codex `done` on its fresh screen (#305) and when a turn ends, at its
    // usage-limit notice too (#381): a `done` agent whose program has a screen reader is read
    // too, and stopped only on a blocking startup screen (#368) or that quota notice.
    let reader = a.kind.as_deref().and_then(screen_reader);
    let done_read = a.state == AgentState::Done && reader.is_some();
    // A claude done at a refused payment, and any agent done while a key here is out, is read
    // too: `no_credit` below says whether it is this one's.
    let key_rows = format!("{}:{}", host.cfg.host, crate::fleet_config::KEY_ACCOUNT);
    let may_be_broke = a.state == AgentState::Done
        && (refused_payment(s, id)
            || s.quotas
                .iter()
                .any(|(k, q)| k.starts_with(&key_rows) && q.exhausted_at(now)));
    if !eligible && !done_read && !may_be_broke {
        not_stuck(host, s, eps, id).await;
        return None;
    }
    let screen = screen(host, s, id).await.unwrap_or_default();
    // The program's own quota notice on a `done` agent's screen, with the reset it names. A
    // bare clock time is read as of when the agent stopped: read against `now`, a notice left
    // on screen long past its reset would name tomorrow's and start a new episode.
    let notice = reader
        .filter(|_| !eligible)
        .and_then(|r| r(&screen, a.since, *chrono::Local::now().offset()))
        .filter(|sc| {
            sc.state == AgentState::Blocked
                && sc.signal == "quota"
                && sc.until.is_none_or(|u| now < u)
        });
    // codex's pre-limit model-switch picker (#385) shows mid-run too, on a worked agent: unlike a
    // startup screen it reads as quota, handed off at once, never answered.
    let on_screen = crate::screens::blocking_screen(a.kind.as_deref(), &screen);
    let picker = on_screen == Some(crate::screens::SWITCH_PICKER_CAUSE);
    let startup = on_screen.filter(|_| !picker);
    let quota_key = a.kind.as_deref().map(|k| agent_quota_kind(host, s, id, k));
    let quota = quota_key
        .as_deref()
        .and_then(|k| s.quotas.get(&format!("{}:{k}", host.cfg.host)));
    let pays_by_key = quota_key
        .as_deref()
        .is_some_and(|k| k.starts_with(crate::fleet_config::KEY_ACCOUNT));
    // As devin's rule: only an agent that stopped inside the outage stopped for it.
    let broke = pays_by_key
        && (refused_payment(s, id)
            || quota.is_some_and(|q| q.stopped_by_outage(a.since + BALANCE_LAG, now)));
    if !eligible
        && notice.is_none()
        && !picker
        && !broke
        && (a.worked.is_some() || startup.is_none())
    {
        not_stuck(host, s, eps, id).await;
        return None;
    }
    // The screen read is a hint only: it may ride along in the message to the lead, never
    // decide the cause or drive an action.
    let hint = stuck_cause(a.kind.as_deref(), &screen, quota, now);
    let mut cause = cause_of(s, id, a, signal_cause(s, id, a, now));
    // A known blocking startup screen (#368) is the one screen read that decides the cause: the
    // agent cannot move until the operator answers it, so its lead hears at once, not after the
    // stall grace. An intentional hold still wins.
    // Only an agent that never worked can sit at a startup screen; one that worked and printed
    // the words is showing prose. The screen names only an otherwise unexplained stop: a
    // hold, a quota or any other signalled cause keeps its own handling.
    let blocked = startup.filter(|_| {
        a.worked.is_none()
            && matches!(
                cause.kind,
                StuckCause::Waiting | StuckCause::Unknown | StuckCause::Permission
            )
    });
    if let Some(why) = blocked {
        cause = Cause::simple(StuckCause::Permission, why);
    }
    // An idle pane with a selection dialog up is waiting on an answer, not idle (#832).
    if matches!(cause.kind, StuckCause::Waiting | StuckCause::Unknown) && dialog_open(&screen) {
        cause = Cause::simple(StuckCause::Permission, "dialog open");
    }
    // Without the host's `quota` signal (#335), the notice itself names the cause.
    if let Some(sc) = &notice
        && matches!(cause.kind, StuckCause::Waiting | StuckCause::Unknown)
    {
        cause = Cause {
            kind: StuckCause::Quota,
            detail: "the program's usage-limit notice is on screen".into(),
            until: sc.until,
        };
    }
    // It outranks a quota signal too: a near reset would only be told, and the picker does not
    // lift at the reset.
    if picker
        && matches!(
            cause.kind,
            StuckCause::Waiting | StuckCause::Unknown | StuckCause::Permission | StuckCause::Quota
        )
    {
        // codex shows the picker below its usage-limit notice too (#393): its reset rides along.
        let until = screen.rfind('■').and_then(|i| {
            let notice = screen[i..].split("\n\n").next().unwrap_or_default();
            let notice = notice.split_whitespace().collect::<Vec<_>>().join(" ");
            try_again_at(&notice, a.since, *chrono::Local::now().offset())
        });
        cause = Cause {
            kind: StuckCause::Quota,
            detail: crate::screens::SWITCH_PICKER_CAUSE.into(),
            until: until.filter(|u| now < *u),
        };
    }
    if broke
        && matches!(
            cause.kind,
            StuckCause::Waiting
                | StuckCause::Unknown
                | StuckCause::Error
                | StuckCause::Account
                | StuckCause::Quota
        )
    {
        cause = Cause::simple(StuckCause::Quota, NO_CREDIT);
    }
    if let Some((_, d)) = &deaf
        && matches!(cause.kind, StuckCause::Waiting | StuckCause::Unknown)
    {
        cause.detail = d.clone();
    }
    // A quota cause takes `until` from the spent window's `resets_at` when there is one: the
    // account row is absolute, while a signal detail is only the countdown as first read.
    if cause.kind == StuckCause::Quota
        && let Some(spent) = spent_reset(a.kind.as_deref(), quota, now)
    {
        cause.until = Some(spent);
    }
    // The deadline is first-seen: while the cause stands, the record's `until` wins — a
    // recomputed countdown would republish `agent.stuck` every pass and push the wait out
    // forever (or lose it on a restart and turn a near quota wait into a handoff).
    if let Some(prev) = s.episodes.get(id)
        && prev.cause.kind() == cause.kind
    {
        cause.until = prev.cause.until().or(cause.until);
    }
    // A signal-written stop still owes the host's classified record (`recorded` unset), and a
    // reset stall ladder (`!stalls[id].is_active()`) needs `agent.stuck` republished so the
    // push/escalation ladder re-enters `Classified`.
    if s.episodes.get(id).is_none_or(|w| {
        !w.recorded
            || w.cause.kind() != cause.kind
            || minute(w.cause.until()) != minute(cause.until)
    }) || !s
        .stalls
        .get(id)
        .is_some_and(crate::stall::Ladder::is_active)
    {
        host.publish(host.presence(Known::AgentStuck(AgentStuck {
            agent: id.to_string(),
            cause: Some(cause.kind),
            detail: cause.detail.clone(),
            until: cause.until,
            session: s.session_of(id),
        })))
        .await;
    }
    let tail = last_n(&screen, 5);
    // Never act on an agent whose work is finished. An account stop still gets its one tell: it
    // is the only notice such an agent gets (#460), and a tell acts on nothing.
    let closed = task_closed(s, id) && cause.kind != StuckCause::Account;
    // The replacement state lives on this incarnation's spawn record. A second automatic
    // request in the same pass is still refused by the hub's sequenced table (#640).
    let busy = cause.kind == StuckCause::Quota && crate::spawn::replacement_open(s, id);
    // A grace stretch: the cause is classified and recorded from the first pass, but the
    // host acts or tells only once the agent has sat in this state for --stall-min.
    // agy's quota line and Codex's usage-limit notice (#335) are the program's own final
    // answer for the turn: unlike a screen hint, waiting out the usual stall grace only leaves
    // the issue parked.
    let immediate = cause.kind == StuckCause::Quota
        && (notice.is_some()
            || picker
            || matches!(a.kind.as_deref(), Some("agy" | "codex"))
                && s.episodes.get(id).and_then(|e| e.program.as_ref()).is_some_and(|p| {
                    matches!(p.cause, crate::state::EpisodeCause::Quota { .. })
                        && a.worked.is_none_or(|w| p.since >= w)
                }))
        // Devin's rate limit is read off its own notice and lasts minutes: the grace would
        // outlast it.
        || (cause.kind == StuckCause::RateLimit && a.kind.as_deref() == Some("devin"));
    if closed || busy || (blocked.is_none() && !immediate && now - start < stall) {
        return Some((cause, tail));
    }
    let handoff = (cause.kind == StuckCause::Quota)
        .then(|| on_quota(host, s, id, now))
        .flatten();
    let ep = eps
        .entry(id.to_string())
        .or_default()
        .for_cause(a, start, cause.kind);
    if let Some(why) = blocked {
        // One tell per episode; `step` leaves a plain permission wait to the HUNG/STALLED push.
        if !ep.told() {
            match tell(
                s,
                id,
                cause.kind,
                format!("{}: {why}", crate::agent_id::short(id)),
            ) {
                Some(act) => {
                    ep.begin(cause.kind);
                    let ok = run(host, s, events, id, a, &cause, &act).await;
                    ep.resolve(&act, ok);
                }
                None => ep.fail(),
            }
        }
        return Some((cause, tail));
    }
    let screen_hint = match &hint {
        Some(h) if h.kind != cause.kind => format!(" · screen hints {}", h.detail),
        _ => String::new(),
    };
    if let Some(act) = step(
        &Ctx {
            s,
            id,
            a,
            hint: &screen_hint,
            now,
            handoff: handoff.as_deref(),
        },
        &cause,
        ep,
    ) {
        match downgrade(host.cfg.stuck_act, s.in_tree(id), s, id, &cause, act) {
            Some(act) => {
                let ok = run(host, s, events, id, a, &cause, &act).await;
                ep.resolve(&act, ok);
            }
            // The act was chosen but its downgrade found nobody to tell.
            None => ep.fail(),
        }
    }
    Some((cause, tail))
}

/// The agent is not stopped: clear its `agent.stuck` record and its episode.
async fn not_stuck(host: &Arc<Host>, s: &State, eps: &mut HashMap<String, Episode>, id: &str) {
    if s.episodes.get(id).is_some_and(|e| e.recorded) {
        host.publish(host.presence(Known::AgentStuck(AgentStuck {
            agent: id.to_string(),
            cause: None,
            detail: "back at work".into(),
            until: None,
            session: s.session_of(id),
        })))
        .await;
    }
    eps.remove(id);
}

/// With `--stuck-act` off, or for a pane outside the fleet tree (never typed into on the
/// fleet's own initiative), the host never types into an agent and never hands its work
/// off: each would-be action becomes one tell to the lead of what it would have done.
/// `None` when there is nobody to tell.
fn downgrade(
    act_ok: bool,
    in_tree: bool,
    s: &State,
    id: &str,
    cause: &Cause,
    act: Act,
) -> Option<Act> {
    if act_ok && in_tree {
        return Some(act);
    }
    let name = crate::agent_id::short(id);
    let text = match act {
        Act::Tell { .. } => return Some(act),
        Act::Handoff { to, extra } => format!("{name} would be handed to {to} ({extra})"),
        Act::Continue => format!("{name} would get a `continue` ({})", cause.detail),
    };
    let why = if in_tree {
        "stuck actions are off (--stuck-act)"
    } else {
        "the pane is outside the tree"
    };
    tell(s, id, cause.kind, format!("{text} — {why}"))
}

/// Runs the chosen act and answers whether it landed, so the episode can move `Acting` →
/// `Acted`/`Failed`. An act the log already holds — the dedupe across restarts — counts as
/// landed: the episode is done, not retried.
async fn run(
    host: &Arc<Host>,
    s: &State,
    events: &[Event],
    id: &str,
    a: &Agent,
    cause: &Cause,
    act: &Act,
) -> bool {
    let name = crate::agent_id::short(id);
    match act {
        Act::Continue => {
            // The log is the dedupe across restarts: one `continue` per episode, like a tell.
            if events.iter().any(|e| {
                e.ts > a.since
                    && matches!(&e.body,
                        Body::Known(Known::MsgSent(m))
                            if m.kind == "CONTINUE" && m.reference == cause.kind.name() && m.to == id)
            }) {
                return true;
            }
            host.publish(host.presence(Known::MsgSent(MsgSent {
                to: id.to_string(),
                kind: "CONTINUE".into(),
                reference: cause.kind.name().into(),
                text: "continue where you stopped".into(),
                closes: Vec::new(),
                group: None,
            })))
            .await
        }
        Act::Tell { to, kind, text } => {
            // The log is the dedupe across restarts: one tell of this kind per episode.
            // Match full agent id, or a legacy short-name tell from this host (no `re`), so
            // same-short-name agents on two hosts never suppress each other and `handoffs()`'s
            // full-id `QUOTA` tell is recognized here too.
            let host_actor_id = host.actor().id;
            // A rate-limit notice names its reset, and `a.since` moves with every state flap of a
            // retrying agent: the same notice (same text) is the dedupe, whenever it was sent (#1069).
            let same_notice = |m: &MsgSent| *kind == "RATE_LIMIT" && m.text == *text;
            if events.iter().any(|e| {
                (e.ts > a.since
                    || matches!(&e.body, Body::Known(Known::MsgSent(m)) if same_notice(m)))
                    && matches!(&e.body,
                        Body::Known(Known::MsgSent(m))
                            if m.kind == *kind
                                && m.to == *to
                                && (m.reference == id
                                    || (m.reference == name
                                        && e.actor.id == host_actor_id
                                        && e.re.is_none())))
            }) {
                return true;
            }
            let mut env = host.presence(Known::MsgSent(MsgSent {
                to: to.clone(),
                kind: kind.clone(),
                reference: id.to_string(),
                text: text.clone(),
                closes: Vec::new(),
                group: None,
            }));
            if let Some(session) = s.session_of(id) {
                env = env.re(session);
            }
            host.publish(env).await
        }
        Act::Handoff { to, extra } => {
            let Some((old_spawn, sp)) = s.spawn_entry_of(id) else {
                return false;
            };
            match crate::handoff::hand_off(
                host,
                s,
                old_spawn,
                sp,
                to,
                extra,
                crate::handoff::Why::Quota,
            )
            .await
            {
                Err(e) => {
                    eprintln!(
                        "agent-fleet host: handoff for {id} on {}: {e:#}",
                        cause.kind.name()
                    );
                    false
                }
                Ok(_) => true,
            }
        }
    }
}

/// #457: automatic context compactions after which an implementer's work moves to a fresh
/// session of its profile.
pub const COMPACTIONS: u32 = 3;

/// #457: the implementers of this host process (`prefix`) worn out by context compactions:
/// `COMPACTIONS` or more this incarnation, the turn over (idle or done, so no work in flight is
/// cut), a spawn record to hand over, no replacement open (also what keeps a host restart from
/// handing it off twice), its tasks not all finished, no PR of its `READY` merged and no retire
/// under way. One that its lead was already
/// asked about (`HANDOFF?` since its latest compaction) is left out. An adopted one is in: its
/// host only asks its lead.
pub fn worn_out<'a>(
    s: &'a State,
    events: &[Event],
    host: &str,
    prefix: &str,
    now: DateTime<Utc>,
) -> Vec<&'a String> {
    s.compactions
        .iter()
        .filter(|(id, c)| {
            c.count >= COMPACTIONS
                && id.starts_with(prefix)
                && s.agents.get(id).is_some_and(|a| {
                    a.host == host
                        && matches!(a.state, AgentState::Idle | AgentState::Done)
                        // A handoff closes the pane, and its running job with it.
                        && !crate::idle::job_holds(a, now)
                })
                && s.roles
                    .get(*id)
                    .is_some_and(|r| r.level == crate::event::Level::Implementer)
                && s.spawn_of(id).is_some_and(|sp| {
                    !matches!(
                        sp.handoff,
                        crate::handoff::Handoff::Requested { .. }
                            | crate::handoff::Handoff::Replaced { .. }
                    ) && !matches!(
                        sp.handoff,
                        crate::handoff::Handoff::Suggested { at }
                            | crate::handoff::Handoff::Failed { at, .. } if at >= c.last
                    )
                })
                // #651: a rate limit stops every agent of the account at once; a handoff
                // then only starts more sessions against the same limit.
                && !rate_limited(s, id, now)
                // Finished work, a merged PR, or a retire under way is nobody's to continue.
                && !task_closed(s, id)
                && !merged(s, events, id)
                && !s.retire_open(id)
        })
        .map(|(id, _)| id)
        .collect()
}

/// Whether a rate limit that has not reset yet holds `id`: its own signal or stuck record, or
/// (`quota_block_reason`) its account's, which for devin any agent of the host may have shown.
pub(crate) fn rate_limited(s: &State, id: &str, now: DateTime<Utc>) -> bool {
    s.episodes.get(id).is_some_and(|e| {
        matches!(e.cause, crate::state::EpisodeCause::RateLimit { until } if until.is_none_or(|u| u > now))
            || e.program.as_ref().is_some_and(|p| {
                matches!(p.cause, crate::state::EpisodeCause::RateLimit { .. })
                    && recorded_reset(p) > now
            })
    }) || s.agents.get(id).is_some_and(|a| {
        a.kind
            .as_deref()
            .is_some_and(|k| crate::spawn::quota_block_reason(s, &a.host, k, now).is_some())
    })
}

/// Whether a PR `id` sent a `READY` for has merged: its work is delivered and merged, whatever its task's state says.
fn merged(s: &State, events: &[Event], id: &str) -> bool {
    events.iter().any(|e| {
        e.actor.id == id
            && matches!(&e.body, Body::Known(Known::MsgSent(m))
                if m.kind == "READY"
                    && crate::state::pr_of(&m.reference, &m.text)
                        .is_some_and(|(slug, n)| s.pr_merged(&State::verdict_key(&slug, n))))
    })
}

/// #457: the one tell that asks `id`'s lead to hand it to a fresh session, saying `why` the
/// host does not: no `--stuck-act`, or its own handoff failed. `cmd` is the handoff command,
/// named only when the host proved it builds (#743); without one, `why` says what stands in the way.
pub fn handoff_suggestion(s: &State, id: &str, cmd: Option<&str>, why: &str) -> MsgSent {
    let name = crate::agent_id::short(id);
    let n = s.compactions.get(id).map_or(0, |c| c.count);
    MsgSent {
        to: crate::doctor::escalate(s, id)
            .unwrap_or(crate::event::COORDINATOR)
            .to_string(),
        kind: "HANDOFF?".into(),
        reference: id.to_string(),
        text: format!(
            "{name} compacted its context {n} times on one PR: hand it to a fresh session{}; {why}",
            cmd.map_or_else(String::new, |c| format!(" (`{c}`)"))
        ),
        closes: Vec::new(),
        group: None,
    }
}

/// #458: the tell that asks domain lead `agent` to hand itself over.
fn rotate_tell(s: &State, agent: &str, tokens: u64, session: &str, threshold: u64) -> MsgSent {
    let name = s
        .spawn_of(agent)
        .map_or(agent, |sp| sp.request.name.as_str());
    // The host never hands an adopted lead over itself (#1382).
    let else_host = if s.adopted(agent) {
        String::new()
    } else {
        format!(
            ". Idle at {}, or idle 4 h past {threshold}, your host hands you over itself",
            2 * threshold
        )
    };
    MsgSent {
        to: agent.to_string(),
        kind: "ROTATE".into(),
        reference: crate::rotate::lead_rotate_ref(session),
        text: format!(
            "your context is at {tokens} tokens, past rotate_at_tokens {threshold}. At your next turn boundary write your handover (open work, decisions, who waits on you) and run `agent-fleet handoff {name} --note '<handover>'`{else_host}"
        ),
        closes: Vec::new(),
        group: None,
    }
}

/// #460: once a turn of the same login ended after an agent stopped on its account (an agent
/// of the same program on the same host, `State::turns`), each such agent of this host process
/// (`prefix`) in the fleet tree is resumed once: one `CONTINUE` `account` when the host may act
/// (`--stuck-act`), else one `RESUME` tell to its lead naming it. So the human's `/login` and
/// one message in any pane resume the rest. A turn from before the stop never counts; the log
/// holds one until the agent ends a turn of its own, however often it stops again.
pub fn account_resumes(
    s: &State,
    events: &[Event],
    host: &str,
    prefix: &str,
    act: bool,
) -> Vec<MsgSent> {
    s.agents
        .iter()
        .filter(|(id, a)| {
            a.host == host && id.starts_with(prefix) && s.in_tree(id) && s.stopped_on_account(id)
        })
        .filter_map(|(id, _)| {
            let stop = s.episodes.get(id)?.program.as_ref()?;
            let fixed = s
                .turns
                .get(&format!("{host}:{}", stop.name))
                .is_some_and(|t| *t > stop.since);
            // One resume until the agent ends a turn of its own: a login broken for this agent
            // alone fails each CONTINUE anew, and each failure is a new stop (#460).
            let own = events
                .iter()
                .filter(|e| {
                    matches!(&e.body, Body::Known(Known::AgentSignal(d))
                        if &d.agent == id && d.signal == "turn_end")
                })
                .map(|e| e.ts)
                .max();
            let sent = events.iter().any(|e| {
                own.is_none_or(|t| e.ts > t)
                    && matches!(&e.body, Body::Known(Known::MsgSent(m))
                        if (m.kind == "CONTINUE" && m.reference == "account" && &m.to == id)
                            || (m.kind == "RESUME" && &m.reference == id))
            });
            if !fixed || sent {
                return None;
            }
            let name = crate::agent_id::short(id);
            Some(if act {
                MsgSent {
                    to: id.clone(),
                    kind: "CONTINUE".into(),
                    reference: "account".into(),
                    text: "the login works again: continue where you stopped".into(),
                    closes: Vec::new(),
                    group: None,
                }
            } else {
                MsgSent {
                    to: crate::doctor::escalate(s, id)
                        .unwrap_or(crate::event::COORDINATOR)
                        .to_string(),
                    kind: "RESUME".into(),
                    reference: id.clone(),
                    text: format!(
                        "{name} stopped on its account and the login works again: tell it to continue (this host does not act, no --stuck-act)"
                    ),
                    closes: Vec::new(),
                    group: None,
                }
            })
        })
        .collect()
}
/// The `ref` of the one `ACCOUNT` notice per host and login (`<host>:<program>`).
fn account_ref(host: &str, program: &str) -> String {
    format!("account:{host}:{program}")
}

/// #460: one `ACCOUNT` notice per host and outage, in place of one per agent. An outage is one
/// login's (the same program on the same host, `State::turns`) since its last turn ended; it
/// names every agent of this host process (`prefix`) in the fleet tree it stopped, to the root
/// coordinator: only a human `/login` fixes it, and `account_resumes` then resumes them. An
/// agent the outage stops after a notice went is named in one more notice, so each stopped
/// agent is named once per outage.
pub fn account_notices(s: &State, events: &[Event], host: &str, prefix: &str) -> Vec<MsgSent> {
    let mut stopped: BTreeMap<&str, Vec<(&String, DateTime<Utc>)>> = BTreeMap::new();
    for (id, a) in &s.agents {
        if a.host != host || !id.starts_with(prefix) || !s.in_tree(id) || !s.stopped_on_account(id)
        {
            continue;
        }
        let Some(stop) = s.episodes.get(id).and_then(|e| e.program.as_ref()) else {
            continue;
        };
        // A turn of the same login since the stop: fixed, `account_resumes`' business.
        if s.turns
            .get(&format!("{host}:{}", stop.name))
            .is_some_and(|t| *t > stop.since)
        {
            continue;
        }
        stopped
            .entry(stop.name.as_str())
            .or_default()
            .push((id, stop.since));
    }
    let to = s
        .coordinator()
        .unwrap_or(crate::event::COORDINATOR)
        .to_string();
    stopped
        .into_iter()
        .filter_map(|(program, agents)| {
            let reference = account_ref(host, program);
            // The outage began after the login's last turn: earlier notices were another's.
            let began = s.turns.get(&format!("{host}:{program}"));
            let last = events
                .iter()
                .filter(|e| {
                    began.is_none_or(|t| e.ts > *t)
                        && matches!(&e.body, Body::Known(Known::MsgSent(m))
                        if m.kind == "ACCOUNT" && m.reference == reference)
                })
                .map(|e| e.ts)
                .max();
            let new: Vec<String> = agents
                .iter()
                .filter(|(_, since)| last.is_none_or(|l| l < *since))
                .map(|(id, _)| crate::agent_id::short(id).to_string())
                .collect();
            if new.is_empty() {
                return None;
            }
            let more = if last.is_some() { " more" } else { "" };
            Some(MsgSent {
                to: to.clone(),
                kind: "ACCOUNT".into(),
                reference,
                text: format!(
                    "the {program} login on {host} stopped {}{more} agent{}: {}. Run /login in any {program} pane there; the host resumes them once a turn of that login ends",
                    new.len(),
                    if new.len() == 1 { "" } else { "s" },
                    new.join(", ")
                ),
                closes: Vec::new(),
                group: None,
            })
        })
        .collect()
}

/// Why an agent that never reached `working` needs a look, or None. An agent that worked,
/// is working or done, or whose task closed is never reported — an idle agent that finished
/// its work stays put. The cause mirrors a stuck signal's: `quota` when the program's
/// account is out on this host (the reset comes from the spent window), `unknown` when it
/// simply never started.
fn never_started(
    state: &State,
    events: &[Event],
    a: &crate::state::Agent,
    sp: &Spawn,
    prof: &Profile,
    host: &str,
    now: DateTime<Utc>,
) -> Option<(StuckCause, Option<DateTime<Utc>>, String)> {
    let id = &sp.request.agent;
    let task_done = sp
        .request
        .issue
        .map(|i| crate::state::task_id(&sp.request.repo, i))
        .and_then(|t| state.tasks.get(&t).map(|t| t.state()))
        .is_some_and(|st| st.is_terminal());
    if state
        .never_started
        .get(id)
        .is_some_and(crate::stall::NeverStarted::has_started)
        // Its record began when it was adopted, not when it started.
        || sp.adopted
        || a.worked.is_some()
        || reached_working(events, id, sp.since)
        || a.state == AgentState::Working
        || a.state == AgentState::Done
        || task_done
    {
        return None;
    }
    // The idle must postdate the outage: an agent already stopped when the account ran out
    // did not stop for quota — it is the plain never-started case below.
    if let Some(q) = state
        .quotas
        .get(&format!("{host}:{}", quota_kind(prof)))
        .filter(|q| q.stopped_by_outage(a.since, now))
    {
        let until = q
            .windows
            .iter()
            .filter(|w| w.used_pct >= 100.0)
            .filter_map(|w| w.resets_at)
            .filter(|r| *r > now)
            .min();
        return Some((
            StuckCause::Quota,
            until,
            format!("{} quota on {host} is exhausted", quota_kind(prof)),
        ));
    }
    let min = chrono::Duration::minutes(prof.handoff_min.unwrap_or(5) as i64);
    if sp.answered().is_some_and(|t| now - t > min) {
        return Some((
            StuckCause::Unknown,
            None,
            format!(
                "never reached working within {}m",
                prof.handoff_min.unwrap_or(5)
            ),
        ));
    }
    None
}

/// The never-started scan: a spawned agent that never reached `working` is reported to the
/// lead — except the one case the fleet acts on: its program is out of quota with the reset
/// far out, so the work moves to the profile's `on_quota` (deduped through `replaces`).
pub(crate) async fn handoffs(
    host: &Arc<Host>,
    state: &State,
    events: &[Event],
    warned: &mut HashSet<String>,
) {
    let Some(_busy) = host.busy_guard("handoffs") else {
        return;
    };
    let prefix = agent_prefix(&host.cfg.host, &host.cfg.session);
    // A config that cannot be read fails the spawn that needs it, which says why; here the
    // flags' checkouts still serve.
    let checkouts = host
        .cfg
        .checkouts_now()
        .unwrap_or_else(|_| host.cfg.checkouts.clone());
    for (id, a) in &state.agents {
        if !id.starts_with(&prefix) {
            continue;
        }
        let Some((old_spawn, sp)) = state
            .spawns
            .iter()
            .filter(|(_, s)| s.request.agent == *id && s.result().is_some_and(|r| r.ok))
            .max_by_key(|(_, s)| s.since)
        else {
            continue;
        };
        if replacement_open(state, id) {
            continue;
        }
        let Some(checkout) = checkouts.get(&sp.request.repo) else {
            continue;
        };
        let (cfg, _) = match load_in(checkout, host.cfg.config_dir.as_deref()) {
            Ok(x) => x,
            Err(e) => {
                if warned.insert(id.clone()) {
                    eprintln!("agent-fleet host: handoff for {id}: {e:#}");
                }
                continue;
            }
        };
        let Some(prof) = cfg.profiles.get(&sp.request.profile) else {
            continue;
        };
        let now = Utc::now();
        let Some((cause, until, why)) =
            never_started(state, events, a, sp, prof, &host.cfg.host, now)
        else {
            continue;
        };
        let name = crate::agent_id::short(id);
        let broke = cause == StuckCause::Quota
            && crate::fleet_config::quota_kind(prof).starts_with(crate::fleet_config::KEY_ACCOUNT);
        let mut text = match cause {
            _ if broke => format!("{name}: {NO_CREDIT}"),
            StuckCause::Quota => format!(
                "{name} is out of quota until {}",
                until
                    .map(|u| crate::ui::at(now, u))
                    .unwrap_or_else(|| "an unknown time".into())
            ),
            _ => format!("{name} {why}"),
        };
        if cause == StuckCause::Quota {
            // Only a KNOWN far reset earns the handoff; an unknown reset is told, not moved.
            let far = broke || until.is_some_and(|u| u - now > crate::stuck::QUOTA_WAIT);
            if far && let Some(to) = crate::stuck::on_quota(host, state, id, now) {
                if host.cfg.stuck_act {
                    match hand_off(
                        host,
                        state,
                        old_spawn,
                        sp,
                        &to,
                        &why,
                        crate::handoff::Why::Quota,
                    )
                    .await
                    {
                        Ok(()) => continue,
                        // The lead hears why and the way through, once, as the QUOTA tell.
                        Err(e) => {
                            if warned.insert(id.clone()) {
                                eprintln!("agent-fleet host: handoff for {id}: {e:#}");
                            }
                            text = format!("{text}; its handoff to {to} failed: {e:#}");
                        }
                    }
                } else {
                    // --stuck-act off: the handoff becomes a would-be tell, deduped in the log
                    // like every tell.
                    text = format!(
                        "{name} would be handed to {to} ({why}) — stuck actions are off (--stuck-act)"
                    );
                }
            }
        }
        // Everything else is a tell: deduped through the folded `State.never_started` state
        // machine (keyed by full agent id and session), so an unwritten tell is retried and
        // same-short-name agents on two hosts never suppress each other.
        let ns = state.never_started.get(id);
        let already_sent = |kind: &str| match kind {
            "QUOTA" => ns.is_some_and(crate::stall::NeverStarted::quota_told),
            "SPAWN-FAILED" => ns.is_some_and(crate::stall::NeverStarted::requester_told),
            "NEVER_STARTED" => ns.is_some_and(crate::stall::NeverStarted::lead_told),
            _ => false,
        };
        let mut tells: Vec<(String, &str)> = Vec::new();
        // The requester may be watching nothing (`--no-wait`): a spawn that never worked is its
        // failure, whether or not the agent has a lead. It gets SPAWN-FAILED instead of the lead's kind.
        // A requester outside the fleet tree is never rung: the coordinator hears instead.
        let requester = (cause != StuckCause::Quota)
            .then(|| state.outcome_recipient_for_work(&sp.by, id, Utc::now()));
        let requester_rerouted = requester
            .as_ref()
            .is_some_and(|to| *to != state.outcome_recipient(&sp.by));
        if let Some(r) = &requester {
            tells.push((r.clone(), "SPAWN-FAILED"));
        }
        if let Some(to) = crate::doctor::escalate(state, id)
            .filter(|l| state.in_tree(l))
            .or_else(|| state.coordinator())
            && requester.as_deref() != Some(to)
        {
            let kind = match cause {
                StuckCause::Quota => "QUOTA",
                _ => "NEVER_STARTED",
            };
            tells.push((to.to_string(), kind));
        }
        let session = state.session_of(id);
        for (to, kind) in tells {
            if already_sent(kind) {
                continue;
            }
            let mut env = host.presence(Known::MsgSent(MsgSent {
                to,
                kind: kind.into(),
                reference: id.clone(),
                text: if kind == "SPAWN-FAILED" && requester_rerouted {
                    format!("{text} {}", crate::state::REROUTED)
                } else {
                    text.clone()
                },
                closes: Vec::new(),
                group: None,
            }));
            if let Some(s) = &session {
                env = env.re(s);
            }
            host.publish(env).await;
        }
    }
}

/// One `msg.sent` per episode — `HUNG` or `STALLED`, the doctor predicates themselves — to
/// whoever a stuck agent on this host reports to: its lead, else an up root-coordinator, else
/// nobody. The ladder (`Classified -> Pushed -> Escalated`) is folded into `State.stalls` keyed
/// by full agent id and guarded by `agent.up` session, so a restart does not re-report, an
/// unwritten push retries on the next pass, and agents sharing a short name on different hosts
/// never suppress each other.
pub(crate) async fn stuck(
    host: &Arc<Host>,
    state: &State,
    events: &[Event],
    seen: &mut crate::stuck::Seen,
) {
    let prefix = agent_prefix(&host.cfg.host, &host.cfg.session);
    let min = chrono::Duration::minutes(host.cfg.stall_min as i64);
    let now = Utc::now();
    for m in
        crate::stuck::account_resumes(state, events, &host.cfg.host, &prefix, host.cfg.stuck_act)
            .into_iter()
            .chain(crate::stuck::account_notices(
                state,
                events,
                &host.cfg.host,
                &prefix,
            ))
    {
        host.publish(host.presence(Known::MsgSent(m))).await;
    }
    // #457: a fresh session of its profile takes over an implementer worn out by compactions.
    for id in crate::stuck::worn_out(state, events, &host.cfg.host, &prefix, chrono::Utc::now()) {
        // #1382: a handoff closes the pane somebody opened by hand: its lead decides that.
        let adopted = state.adopted(id);
        if adopted || !host.cfg.stuck_act {
            // #743: the ring names only a command its host could run now.
            let why = if adopted {
                "it was started by hand, so its host does not hand it over itself"
            } else {
                "this host does not act, no --stuck-act"
            };
            let cmd = match state.spawn_entry_of(id) {
                None => Err("it has no spawn record".to_string()),
                Some((_, sp))
                    if !crate::handoff::may_request(&sp.handoff, crate::handoff::Why::Manual) =>
                {
                    Err(format!("its handoff is {:?}", sp.handoff))
                }
                Some((_, sp)) => {
                    let to = &sp.request.profile;
                    host_handoff_request(host, state, sp, to, "")
                        .await
                        .map(|_| format!("agent-fleet handoff {} --to {to}", sp.request.name))
                        .map_err(|e| format!("{e:#}"))
                }
            };
            let m = match cmd {
                Ok(cmd) => crate::stuck::handoff_suggestion(state, id, Some(&cmd), why),
                Err(e) => crate::stuck::handoff_suggestion(
                    state,
                    id,
                    None,
                    &format!("{why}; `agent-fleet handoff` would fail: {e}"),
                ),
            };
            host.publish(host.presence(Known::MsgSent(m))).await;
            continue;
        }
        let Some((old_spawn, sp)) = state.spawn_entry_of(id) else {
            continue;
        };
        let n = state.compactions.get(id).map_or(0, |c| c.count);
        let note = format!("its context was compacted {n} times; a fresh session continues");
        if let Err(err) = hand_off(
            host,
            state,
            old_spawn,
            sp,
            &sp.request.profile,
            &note,
            crate::handoff::Why::Worn,
        )
        .await
        {
            // The lead decides instead: one HANDOFF? naming why the host could not.
            eprintln!("agent-fleet host: {id}: handoff after {n} compactions: {err:#}");
            let why = format!("the host's own handoff failed: {err:#}");
            let m = crate::stuck::handoff_suggestion(state, id, None, &why);
            host.publish(host.presence(Known::MsgSent(m))).await;
        }
    }
    // #458: a domain-lead past `rotate_at_tokens` is asked to hand itself over; idle at twice
    // that, or idle 4 h past it, its host hands it over.
    let threshold = host.cfg.config_dir.as_deref().and_then(|d| {
        crate::fleet_config::coordinator_rotate_at_tokens(d)
            .ok()
            .flatten()
    });
    if let Some(threshold) = threshold {
        let now = chrono::Utc::now();
        let sizes = crate::rotate::context_sizes(state, &host.cfg.host, &host.cfg.data_dir, now);
        let due = crate::rotate::lead_rotations(
            state,
            events,
            &sizes,
            &host.cfg.host,
            &prefix,
            threshold,
            now,
        );
        for r in due {
            match r {
                crate::rotate::LeadRotation::HandOff { agent, why, .. } if host.cfg.stuck_act => {
                    let Some((old_spawn, sp)) = state.spawn_entry_of(&agent) else {
                        continue;
                    };
                    let note = format!("{why}; a fresh session continues from its handover");
                    if let Err(err) = hand_off(
                        host,
                        state,
                        old_spawn,
                        sp,
                        &sp.request.profile,
                        &note,
                        crate::handoff::Why::Worn,
                    )
                    .await
                    {
                        eprintln!("agent-fleet host: {agent}: lead handoff: {err:#}");
                        let why = format!("{why}; the host's own handoff failed: {err:#}");
                        let m = crate::stuck::handoff_suggestion(state, &agent, None, &why);
                        host.publish(host.presence(Known::MsgSent(m))).await;
                    }
                }
                crate::rotate::LeadRotation::HandOff { agent, why, .. } => {
                    let why = format!("{why}; this host does not act, no --stuck-act");
                    let m = crate::stuck::handoff_suggestion(state, &agent, None, &why);
                    host.publish(host.presence(Known::MsgSent(m))).await;
                }
                crate::rotate::LeadRotation::Nudge {
                    agent,
                    tokens,
                    session,
                } => {
                    let m = rotate_tell(state, &agent, tokens, &session, threshold);
                    host.publish(host.presence(Known::MsgSent(m))).await;
                }
            }
        }
    }
    for (id, a) in &state.agents {
        if !id.starts_with(&prefix) {
            continue;
        }
        // Why the agent is stopped: read its screen, record `agent.stuck`, act once per episode.
        let cause = crate::stuck::check(host, state, events, &mut seen.episodes, id, a, now).await;
        // An intentional hold and a resource wait are no stall, and an agent stopped on its
        // account waits on a login (#460): no push, no escalation. Its ACCOUNT notice says so.
        let suppressed = state.stopped_on_account(id)
            // Parked on a rate limit or quota that has not lifted: nothing to page (#808).
            || crate::stuck::limited(state, id, now)
            || cause
                .as_ref()
                .is_some_and(|(c, _)| matches!(c.kind, StuckCause::Held | StuckCause::Resource));
        if suppressed {
            continue;
        }
        let Some(ladder) = state.stalls.get(id) else {
            continue;
        };
        // A cause first classified this pass earns no push yet: a hold or queue record landing
        // between the verdict and the next pass turns the page into one a wait never earned.
        // Only a cause already folded into `State.stalls` on an earlier pass may page a lead.
        if let crate::stall::Ladder::Classified {
            cause: recorded, ..
        } = ladder
            && cause.as_ref().is_none_or(|(c, _)| c.kind != *recorded)
        {
            continue;
        }
        let deaf = crate::doctor::deaf(state, id, a, now, min);
        let Some((kind, mut text)) = crate::doctor::hung(state, id, a, now)
            .map(|d| ("HUNG", d))
            .or_else(|| crate::doctor::stalled(a, now, min).map(|d| ("STALLED", d)))
            .map(|(k, d)| match &deaf {
                Some((_, t)) => (k, format!("{d}; {t}")),
                None => (k, d),
            })
            .or_else(|| deaf.map(|(_, d)| ("STALLED", d)))
        else {
            continue;
        };
        if let Some((c, tail)) = &cause {
            text = match c.kind {
                StuckCause::Permission | StuckCause::Waiting | StuckCause::Unknown
                    if !tail.is_empty() =>
                {
                    format!("{text}; {} — {tail}", c.kind.name())
                }
                _ => format!("{text}; {}", c.kind.name()),
            };
        }
        let session = state.session_of(id);
        match ladder {
            crate::stall::Ladder::None { .. } => {}
            crate::stall::Ladder::Classified { .. } => {
                let Some(to) = crate::doctor::escalate(state, id) else {
                    continue;
                };
                // State advances only when the `msg.sent` folds, so an unwritten push retries.
                let mut env = host.presence(Known::MsgSent(MsgSent {
                    to: to.into(),
                    kind: kind.into(),
                    reference: id.clone(),
                    text,
                    closes: Vec::new(),
                    group: None,
                }));
                if let Some(s) = &session {
                    env = env.re(s);
                }
                host.publish(env).await;
            }
            crate::stall::Ladder::Pushed { .. } | crate::stall::Ladder::Escalated { .. } => {
                if let Some(to) = next_escalation(state, id, min, now) {
                    let mut env = host.presence(Known::MsgSent(MsgSent {
                        to,
                        kind: "ESCALATED".into(),
                        reference: id.clone(),
                        text: format!("{text}; its lead did not react"),
                        closes: Vec::new(),
                        group: None,
                    }));
                    if let Some(s) = &session {
                        env = env.re(s);
                    }
                    host.publish(env).await;
                }
            }
        }
    }
}

/// The next lead up `id`'s chain to tell: the standing `HUNG`/`STALLED` push or `ESCALATED`
/// rung was delivered (`msg.delivered` matched by its `msg_id`) at least `min` ago, its
/// recipient has not worked strictly after that delivery, and the next live link up the chain
/// exists and has not already been told in this episode. `None` while the current recipient
/// may still react or the chain ended at the root.
fn next_escalation(
    state: &State,
    id: &str,
    min: chrono::Duration,
    now: DateTime<Utc>,
) -> Option<String> {
    let ladder = state.stalls.get(id)?;
    let (lead, delivered_at) = ladder.current_delivery()?;
    if now - delivered_at < min {
        return None;
    }
    if state.agents.get(lead).is_some_and(|l| {
        l.state == AgentState::Working || l.worked.is_some_and(|w| w > delivered_at)
    }) {
        return None;
    }
    let next = crate::doctor::escalate(state, lead)?;
    (next != id && !ladder.already_told(next) && state.agents.contains_key(next))
        .then(|| next.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::spawn::tests::{
        CFG, actor, agy_valid, cfg, checkout, host_actor, msgs, pane_read, req, run, run_act,
        run_with, signal, stalled_state,
    };
    use crate::state::Quota;
    use chrono::TimeZone;
    use std::path::Path;

    const DEVIN_LOG_LIMIT: &str = "2026-12-19T08:42:03.123456Z  WARN chisel_core::translator: ACP: agent error (Unavailable): Reached free model rate limit. Upgrade to Max for higher limits. Your limit will reset in 19 minutes (at 09:01 UTC).";

    #[test]
    fn a_devin_log_rate_limit_line_names_its_reset() {
        let at = |h, m| Utc.with_ymd_and_hms(2026, 12, 19, h, m, 0).unwrap();
        let (since, now) = (at(8, 0), at(8, 43));
        assert_eq!(devin_log_reset(DEVIN_LOG_LIMIT, since, now), Some(at(9, 1)));
        // No clock time: the countdown counts from the line's own time.
        let counted = DEVIN_LOG_LIMIT.replace(" (at 09:01 UTC)", "");
        assert_eq!(
            devin_log_reset(&counted, since, now),
            Some(
                at(8, 42)
                    + Duration::minutes(19)
                    + Duration::seconds(3)
                    + Duration::microseconds(123456)
            )
        );
        // Over, older than the agent, or not the ACP error: nothing.
        assert_eq!(devin_log_reset(DEVIN_LOG_LIMIT, since, at(9, 2)), None);
        assert_eq!(devin_log_reset(DEVIN_LOG_LIMIT, at(8, 50), now), None);
        let other = DEVIN_LOG_LIMIT.replace("ACP: agent error", "reading about rate limit");
        assert_eq!(devin_log_reset(&other, since, now), None);
    }

    #[test]
    fn a_devin_log_is_found_by_its_pid_alone() {
        let dir = tempfile::tempdir().unwrap();
        for n in [
            "devin_20261219-084201_4242.log",
            "devin_20261219-084201_14242.log",
            "other_42.log",
        ] {
            std::fs::write(dir.path().join(n), "").unwrap();
        }
        let found = devin_log_of(dir.path(), 4242).unwrap();
        assert!(found.ends_with("devin_20261219-084201_4242.log"));
        assert!(devin_log_of(dir.path(), 42).is_none());
    }

    /// #460: a claude agent herdr shows `done` after its turn failed on its account is read,
    /// so its ACCOUNT tell goes; a plain `done` one is not.
    #[test]
    fn a_done_agent_stopped_on_its_account_is_read_for_its_cause() {
        let now = Utc::now();
        let mut s = State::default();
        let a: Agent = serde_json::from_value(serde_json::json!({
            "host": "h", "kind": "claude", "state": "done", "since": now
        }))
        .unwrap();
        s.agents.insert("agent:h/s/a".into(), a.clone());
        assert!(!eligible(&s, "agent:h/s/a", &a, false, now));
        s.episodes.insert(
            "agent:h/s/a".into(),
            crate::state::signalled("account", Some("authentication_failed"), "claude", now)
                .unwrap(),
        );
        assert!(eligible(&s, "agent:h/s/a", &a, false, now));
    }

    #[test]
    fn a_spawned_claude_agent_reads_its_profiles_quota_account() {
        let dir = tempfile::tempdir().unwrap();
        let machine = dir.path().join("machine");
        std::fs::create_dir(&machine).unwrap();
        std::fs::write(
            machine.join("fleet.toml"),
            r#"session = "s"
brief = "b.md"
[profiles.work]
kind = "claude"
env = { CLAUDE_CONFIG_DIR = "~/.claude-work" }
[[rules]]
profile = "work"
"#,
        )
        .unwrap();
        let checkout = dir.path().join("co");
        std::fs::create_dir(&checkout).unwrap();
        let cfg = crate::host::Config {
            host: "h".into(),
            session: "s".into(),
            mux: crate::mux::Mux::herdr(dir.path().join("none.sock")),
            replica: dir.path().join("replica.db"),
            data_dir: dir.path().to_path_buf(),
            repos: Vec::new(),
            checkouts: [("o/r".to_string(), checkout)].into_iter().collect(),
            config_dir: Some(machine),
            locks: Vec::new(),
            heavy_root: None,
            stall_min: 15,
            waiting_min: 10,
            stuck_act: false,
            scratch: None,
        };
        let host = Host::new(
            cfg,
            crate::client::Client::new(
                "http://127.0.0.1:1",
                "t".into(),
                dir.path().join("spool.jsonl"),
            ),
            crate::store::Store::open(&dir.path().join("replica.db")).unwrap(),
        );
        let mut s = State::default();
        s.spawns.insert(
            "req1".into(),
            crate::state::Spawn::requested(
                crate::event::SpawnRequested {
                    name: "w-7".into(),
                    agent: "agent:h/s/w-7".into(),
                    host: "h".into(),
                    session: "s".into(),
                    repo: "o/r".into(),
                    issue: Some(7),
                    branch: "w-7".into(),
                    profile: "work".into(),
                    brief: String::new(),
                    level: None,
                    lead: None,
                    worktree: None,
                    in_place: false,
                    replaces: None,
                    handoff: None,
                    takes_name: None,
                    expect: None,
                    mcp: Vec::new(),
                    why: String::new(),
                },
                "agent:h/s/lead".into(),
                String::new(),
                Utc::now(),
            ),
        );
        assert_eq!(
            agent_quota_kind(&host, &s, "agent:h/s/w-7", "claude"),
            "claude@~/.claude-work"
        );
        assert_eq!(
            agent_quota_kind(&host, &s, "agent:h/s/w-7", "codex"),
            "codex",
            "only claude splits accounts"
        );
        assert_eq!(
            agent_quota_kind(&host, &s, "agent:h/s/hand-started", "claude"),
            "claude",
            "without a spawn profile there is only the stock account"
        );
    }

    /// #457: an implementer whose context was compacted 3 times this incarnation is worn out
    /// once its turn is over; its lead is asked once per compaction without --stuck-act.
    #[test]
    fn an_implementer_compacted_three_times_is_worn_out_once_its_turn_is_over() {
        use crate::event::{
            Actor, ActorKind, AgentDown, AgentSignal, AgentStateChanged, AgentUp, Envelope, Level,
        };
        let t0 = Utc::now() - Duration::minutes(30);
        let (a, c) = ("agent:h/s/a", "agent:h/s/c");
        let ev = |mins: i64, actor: &str, body| {
            let mut e = Envelope::new(
                Actor {
                    kind: if actor.starts_with("host:") {
                        ActorKind::Host
                    } else {
                        ActorKind::Agent
                    },
                    id: actor.into(),
                },
                "p",
                body,
            )
            .into_event();
            e.ts = t0 + Duration::minutes(mins);
            e
        };
        let up = |id: &str| {
            ev(
                0,
                "host:h",
                Known::AgentUp(AgentUp {
                    agent: id.into(),
                    host: "h".into(),
                    kind: Some("claude".into()),
                    state: AgentState::Done,
                    pane: None,
                }),
            )
        };
        let role = |id: &str, level, lead: Option<&str>| {
            ev(
                0,
                c,
                Known::AgentRole(crate::event::AgentRole {
                    agent: id.into(),
                    level: Some(level),
                    lead: lead.map(str::to_string),
                    domain: None,
                }),
            )
        };
        let spawn = |id: &str, name: &str| {
            ev(
                0,
                c,
                Known::SpawnRequested(Box::new(crate::event::SpawnRequested {
                    expect: None,
                    name: name.into(),
                    agent: id.into(),
                    host: "h".into(),
                    session: "s".into(),
                    repo: "o/r".into(),
                    issue: Some(7),
                    branch: "b".into(),
                    profile: "cl".into(),
                    brief: "do it".into(),
                    level: Some(Level::Implementer),
                    lead: Some(c.into()),
                    worktree: None,
                    replaces: None,
                    handoff: None,
                    takes_name: None,
                    in_place: false,
                    mcp: Vec::new(),
                    why: "t".into(),
                })),
            )
        };
        let compact = |mins, id: &str| {
            ev(
                mins,
                id,
                Known::AgentSignal(AgentSignal {
                    agent: id.into(),
                    program: "claude".into(),
                    signal: "compacting".into(),
                    detail: None,
                }),
            )
        };
        let state = |mins, id: &str, st| {
            ev(
                mins,
                "host:h",
                Known::AgentState(AgentStateChanged {
                    bg_job: None,
                    agent: id.into(),
                    state: st,
                    session: None,
                }),
            )
        };
        let mut log = vec![
            up(a),
            up(c),
            role(c, Level::RootCoordinator, None),
            role(a, Level::Implementer, Some(c)),
            spawn(a, "a"),
            spawn(c, "c"),
        ];
        for m in 1..=3 {
            log.push(compact(m, c)); // a lead is never worn out
        }
        let worn = |log: &[Event]| -> Vec<String> {
            worn_out(&State::fold(log), log, "h", "agent:h/s/", Utc::now())
                .into_iter()
                .cloned()
                .collect()
        };
        log.push(compact(1, a));
        log.push(compact(2, a));
        assert!(worn(&log).is_empty(), "two compactions");
        log.push(compact(3, a));
        log.push(state(3, a, AgentState::Working));
        assert!(worn(&log).is_empty(), "mid-turn: no work in flight is cut");
        log.push(state(4, a, AgentState::Done));
        assert_eq!(worn(&log), [a]);
        // #1221: a running background job is work in flight too.
        let mut busy = State::fold(&log);
        let mut running = busy.agents[a].clone();
        running.bg_job = true;
        busy.agents.insert(a.into(), running);
        assert!(worn_out(&busy, &log, "h", "agent:h/s/", Utc::now()).is_empty());
        // A job that never ends holds it no longer than `HELD_CAP` of idling.
        let later = busy.agents[a].since + crate::idle::HELD_CAP;
        assert_eq!(worn_out(&busy, &log, "h", "agent:h/s/", later), [a]);
        // #651: devin's `PreCompact` fires for every background attempt, retries under a
        // rate limit included; only its `PostCompaction` is a compaction.
        let devin = |mins, signal: &str| {
            ev(
                mins,
                a,
                Known::AgentSignal(AgentSignal {
                    agent: a.into(),
                    program: "devin".into(),
                    signal: signal.into(),
                    detail: None,
                }),
            )
        };
        let mut dv = log[..6].to_vec();
        dv.push(state(1, a, AgentState::Done));
        let limited = |mins, wait: &str| {
            let mut e = devin(mins, "rate_limit");
            if let Body::Known(Known::AgentSignal(d)) = &mut e.body {
                d.detail = Some(format!("rate limit resets in {wait}"));
            }
            e
        };
        dv.push(limited(2, "90 minutes"));
        dv.extend((0..16).map(|_| devin(3, "compacting")));
        let st = State::fold(&dv);
        assert!(!st.compactions.contains_key(a), "attempts are not counted");
        assert_eq!(
            st.episodes[a].cause.kind(),
            StuckCause::RateLimit,
            "nor hide the limit"
        );
        dv.extend((4..7).map(|m| devin(m, "compacted")));
        assert!(worn(&dv).is_empty(), "never while rate limited");
        dv.push(devin(6, "idle"));
        assert!(worn(&dv).is_empty(), "an idle notice does not lift it");
        dv.push(devin(7, "turn_end"));
        assert_eq!(worn(&dv), [a]);
        dv.push(ev(
            8,
            "host:h",
            Known::AgentStuck(crate::event::AgentStuck {
                agent: a.into(),
                cause: Some(StuckCause::RateLimit),
                detail: "rate limited".into(),
                until: None,
                session: None,
            }),
        ));
        assert!(
            worn(&dv).is_empty(),
            "a rate-limit stuck record holds it too"
        );
        dv.pop();
        // A limit past its reset holds nothing.
        dv.push(limited(8, "1 minutes"));
        assert_eq!(worn(&dv), [a]);
        // Devin's limit is the account's: a sibling's screen holds this agent too.
        let b = "agent:h/s/b";
        let mut sibling = up(b);
        let mut own = up(a);
        for e in [&mut sibling, &mut own] {
            if let Body::Known(Known::AgentUp(u)) = &mut e.body {
                u.kind = Some("devin".into());
            }
        }
        dv[0] = own;
        let mut theirs = limited(9, "90 minutes");
        if let Body::Known(Known::AgentSignal(d)) = &mut theirs.body {
            d.agent = b.into();
        }
        dv.extend([sibling, theirs]);
        assert!(worn(&dv).is_empty(), "a sibling's limit is this login's");
        // `compacted` ends a `compacting` episode and no other one; Claude counts it once.
        let mut cl = log[..6].to_vec();
        cl.extend([compact(1, a), devin(2, "compacted")]);
        if let Body::Known(Known::AgentSignal(d)) = &mut cl[7].body {
            d.program = "claude".into();
        }
        let st = State::fold(&cl);
        assert_eq!(st.compactions[a].count, 1);
        assert!(!st.episodes.contains_key(a));
        cl.extend([limited(3, "90 minutes"), devin(4, "compacted")]);
        assert_eq!(
            State::fold(&cl).episodes[a].cause.kind(),
            StuckCause::RateLimit
        );
        // Finished work, or a retire under way, is not handed on.
        let mut st = State::fold(&log);
        st.tasks.insert(
            "t".into(),
            crate::state::task_for_test(
                "p",
                "T",
                crate::event::TaskState::Completed,
                Some(a.into()),
                t0,
            ),
        );
        assert!(
            worn_out(&st, &log, "h", "agent:h/s/", Utc::now()).is_empty(),
            "its task is done"
        );
        let mut retiring = log.clone();
        retiring.push(ev(
            4,
            c,
            Known::RetireRequested(crate::event::RetireRequested {
                agent: a.into(),
                host: "h".into(),
                decide: None,
                rule: None,
                replace_lead: None,
            }),
        ));
        assert!(worn(&retiring).is_empty(), "a retire under way");
        // A READY PR merged: delivered, never handed on (qaf457 a); an unmerged one is no bar.
        let mut ready = log.clone();
        ready.push(ev(
            4,
            a,
            Known::MsgSent(MsgSent {
                to: c.into(),
                kind: "READY".into(),
                reference: "o/r#12".into(),
                text: "t".into(),
                closes: vec![],
                group: None,
            }),
        ));
        assert_eq!(worn(&ready), [a], "READY, not merged");
        ready.push(ev(
            4,
            c,
            Known::MergeDone(crate::event::MergeDone {
                repo: "o/r".into(),
                pr: 12,
                sha: "s".into(),
                commit: Some("m".into()),
                skip_review: None,
            }),
        ));
        assert!(worn(&ready).is_empty(), "its PR merged");
        // No spawn record: nothing to hand over.
        let mut st = State::fold(&log);
        st.spawns.retain(|_, sp| sp.request.agent != a);
        assert!(
            worn_out(&st, &log, "h", "agent:h/s/", Utc::now()).is_empty(),
            "no spawn record"
        );
        // A replacement already requested (and not failed): the restart dedupe.
        let mut replaced = log.clone();
        let mut r = spawn("agent:h/s/a-2", "a-2");
        if let Body::Known(Known::SpawnRequested(q)) = &mut r.body {
            q.replaces = Some(a.into());
        }
        replaced.push(r);
        assert!(worn(&replaced).is_empty(), "a replacement is open");
        // A failed replacement is tried once per compaction, not once per pass.
        let mut failed = replaced.clone();
        let mut res = ev(
            4,
            "host:h",
            Known::SpawnResult(crate::event::SpawnResult {
                branch: None,
                agent: "agent:h/s/a-2".into(),
                ok: false,
                pane: None,
                worktree: None,
                error: Some("x".into()),
            }),
        );
        res.re = Some(failed.last().unwrap().id.clone());
        failed.push(res);
        assert!(worn(&failed).is_empty(), "failed since the last compaction");
        failed.push(compact(6, a));
        assert_eq!(worn(&failed), [a], "a later compaction retries");
        assert!(
            worn_out(&State::fold(&log), &log, "h", "agent:h/t/", Utc::now()).is_empty(),
            "another session's"
        );
        // Without --stuck-act its lead is asked, once per compaction.
        let st = State::fold(&log);
        let m = handoff_suggestion(
            &st,
            a,
            Some("agent-fleet handoff a --to p"),
            "no --stuck-act",
        );
        assert_eq!(
            (m.to.as_str(), m.kind.as_str(), m.reference.as_str()),
            (c, "HANDOFF?", a)
        );
        assert!(m.text.contains("3 times"), "{}", m.text);
        assert!(
            m.text.contains("(`agent-fleet handoff a --to p`)"),
            "{}",
            m.text
        );
        // #743: no command it could not prove, only why.
        let none = handoff_suggestion(&st, a, None, "it has no spawn record");
        assert!(!none.text.contains("agent-fleet handoff"), "{}", none.text);
        assert!(!none.text.contains("<its profile>"), "{}", none.text);
        log.push(ev(5, "host:h", Known::MsgSent(m)));
        assert!(worn(&log).is_empty(), "asked");
        log.push(compact(6, a));
        assert_eq!(worn(&log), [a], "asked again after a later compaction");
        // A new incarnation starts at zero.
        log.push(ev(
            7,
            "host:h",
            Known::AgentDown(AgentDown {
                agent: a.into(),
                reason: None,
                session: None,
            }),
        ));
        log.push(up(a));
        assert!(!State::fold(&log).compactions.contains_key(a));
    }

    /// #460: one ACCOUNT notice per host and outage goes to the coordinator, naming every agent
    /// the outage stopped; a later outage is a new one.
    #[test]
    fn one_account_notice_per_host_and_outage_names_every_agent_it_stopped() {
        use crate::event::{Actor, ActorKind, AgentSignal, AgentUp, Envelope};
        let t0 = Utc::now() - Duration::minutes(30);
        let ev = |mins: i64, actor: (ActorKind, &str), body| {
            let mut e = Envelope::new(
                Actor {
                    kind: actor.0,
                    id: actor.1.into(),
                },
                "p",
                body,
            )
            .into_event();
            e.ts = t0 + Duration::minutes(mins);
            e
        };
        let up = |name: &str| {
            ev(
                0,
                (ActorKind::Host, "host:h"),
                Known::AgentUp(AgentUp {
                    agent: format!("agent:h/s/{name}"),
                    host: "h".into(),
                    kind: Some("claude".into()),
                    state: AgentState::Done,
                    pane: None,
                }),
            )
        };
        let sig = |mins, agent: &str, signal: &str| {
            ev(
                mins,
                (ActorKind::Agent, agent),
                Known::AgentSignal(AgentSignal {
                    agent: agent.into(),
                    program: "claude".into(),
                    signal: signal.into(),
                    detail: None,
                }),
            )
        };
        let (a, b, l, c) = ("agent:h/s/a", "agent:h/s/b", "agent:h/s/l", "agent:h/s/c");
        let role = |agent: &str, level, lead: Option<&str>| {
            ev(
                0,
                (ActorKind::Agent, c),
                Known::AgentRole(crate::event::AgentRole {
                    agent: agent.into(),
                    level: Some(level),
                    lead: lead.map(str::to_string),
                    domain: None,
                }),
            )
        };
        use crate::event::Level;
        let mut log = vec![
            up("a"),
            up("b"),
            up("l"),
            up("c"),
            role(c, Level::RootCoordinator, None),
            role(l, Level::DomainLead, Some(c)),
            role(a, Level::Implementer, Some(l)),
            role(b, Level::Implementer, Some(l)),
        ];
        log.push(sig(1, c, "turn_end"));
        log.push(sig(2, a, "account"));
        log.push(sig(2, b, "account"));
        log.push(sig(2, l, "account"));
        let notices = |log: &[Event]| account_notices(&State::fold(log), log, "h", "agent:h/s/");
        let got = notices(&log);
        assert_eq!(got.len(), 1, "one notice for the outage: {got:?}");
        assert_eq!((got[0].to.as_str(), got[0].kind.as_str()), (c, "ACCOUNT"));
        for name in ["a", "b", "l"] {
            assert!(got[0].text.contains(name), "{}", got[0].text);
        }
        assert!(got[0].text.contains("stopped 3 agents"), "{}", got[0].text);
        // The per-agent step says nothing of its own.
        let s = State::fold(&log);
        let ag = &s.agents[a];
        let mut ep = Episode::default();
        let ep = ep.for_cause(ag, ag.since, StuckCause::Account);
        let ctx = Ctx {
            s: &s,
            id: a,
            a: ag,
            hint: "",
            now: Utc::now(),
            handoff: None,
        };
        let cause = Cause {
            kind: StuckCause::Account,
            detail: String::new(),
            until: None,
        };
        assert!(step(&ctx, &cause, ep).is_none());
        // Sent: nothing again for the same agents.
        log.push(ev(
            3,
            (ActorKind::Host, "host:h"),
            Known::MsgSent(got[0].clone()),
        ));
        assert!(notices(&log).is_empty());
        // The coordinator itself stops later in the same outage: named once, as "more".
        log.push(sig(4, c, "account"));
        let more = notices(&log);
        assert_eq!(more.len(), 1, "{more:?}");
        assert!(more[0].text.contains("1 more agent: c"), "{}", more[0].text);
        log.push(ev(
            5,
            (ActorKind::Host, "host:h"),
            Known::MsgSent(more[0].clone()),
        ));
        assert!(notices(&log).is_empty());
        // A turn of the login fixes the outage: no notice; `account_resumes` takes over.
        log.push(sig(6, "agent:h/s/l", "turn_end"));
        let fixed = State::fold(&log);
        assert!(account_notices(&fixed, &log, "h", "agent:h/s/").is_empty());
        // A later outage is a new one: its stops are named again.
        log.push(sig(7, a, "account"));
        let again = notices(&log);
        assert_eq!(again.len(), 1, "{again:?}");
        assert!(again[0].text.contains("1 agent: a"), "{}", again[0].text);
    }

    /// #460: after a login expiry, an agent stopped on its account gets one CONTINUE once a turn
    /// of the same login (same host, same program) ends after its stop; a turn from before the
    /// stop, another host's or another program's never resumes it.
    #[test]
    fn a_turn_of_the_same_login_after_the_stop_resumes_an_agent_stopped_on_its_account() {
        use crate::event::{Actor, ActorKind, AgentSignal, AgentUp, Envelope};
        let t0 = Utc::now() - Duration::minutes(30);
        let ev = |mins: i64, actor: (ActorKind, &str), body| {
            let mut e = Envelope::new(
                Actor {
                    kind: actor.0,
                    id: actor.1.into(),
                },
                "p",
                body,
            )
            .into_event();
            e.ts = t0 + Duration::minutes(mins);
            e
        };
        let up = |name: &str, host: &str| {
            ev(
                0,
                (ActorKind::Host, "host:h"),
                Known::AgentUp(AgentUp {
                    agent: format!("agent:{host}/s/{name}"),
                    host: host.into(),
                    kind: Some("claude".into()),
                    state: AgentState::Done,
                    pane: None,
                }),
            )
        };
        let sig = |mins, agent: &str, program: &str, signal: &str| {
            ev(
                mins,
                (ActorKind::Agent, agent),
                Known::AgentSignal(AgentSignal {
                    agent: agent.into(),
                    program: program.into(),
                    signal: signal.into(),
                    detail: None,
                }),
            )
        };
        let (a, c) = ("agent:h/s/a", "agent:h/s/c");
        let role = |agent: &str, level, lead: Option<&str>| {
            ev(
                0,
                (ActorKind::Agent, c),
                Known::AgentRole(crate::event::AgentRole {
                    agent: agent.into(),
                    level: Some(level),
                    lead: lead.map(str::to_string),
                    domain: None,
                }),
            )
        };
        let mut log = vec![
            up("a", "h"),
            up("c", "h"),
            up("x", "k"),
            role(c, crate::event::Level::RootCoordinator, None),
            role(a, crate::event::Level::Implementer, Some(c)),
        ];
        log.push(sig(1, c, "claude", "turn_end")); // before the stop
        log.push(sig(2, a, "claude", "account"));
        // Claude's idle_prompt a minute later keeps the stop.
        log.push(sig(3, a, "claude", "idle"));
        log.push(sig(3, "agent:k/s/x", "claude", "turn_end")); // another host's login
        log.push(sig(4, c, "codex", "turn_end")); // another program's
        let resumes =
            |log: &[Event]| account_resumes(&State::fold(log), log, "h", "agent:h/s/", true);
        assert!(resumes(&log).is_empty(), "nothing proves this login fixed");
        log.push(sig(5, c, "claude", "turn_end"));
        let got = resumes(&log);
        assert_eq!(got.len(), 1, "{got:?}");
        assert_eq!((got[0].to.as_str(), got[0].kind.as_str()), (a, "CONTINUE"));
        assert_eq!(got[0].reference, "account");
        log.push(ev(
            6,
            (ActorKind::Host, "host:h"),
            Known::MsgSent(got[0].clone()),
        ));
        assert!(resumes(&log).is_empty(), "already sent");
        // The CONTINUE fails: a stops again. The turn at minute 5 does not resume that stop.
        log.push(sig(7, a, "claude", "account"));
        assert!(resumes(&log).is_empty(), "a turn from before the new stop");
        // Nor does a later turn of its login: a has not ended a turn of its own since its last
        // resume, so its login may be broken for it alone. No loop.
        log.push(sig(8, c, "claude", "turn_end"));
        assert!(resumes(&log).is_empty(), "one resume until a ends a turn");
        // a works again and ends a turn; a later outage is resumed again. Without --stuck-act
        // the lead is told instead, once; another session's agents are not this process's.
        log.push(sig(9, a, "claude", "prompt"));
        log.push(sig(10, a, "claude", "turn_end"));
        log.push(sig(11, a, "claude", "account"));
        log.push(sig(12, c, "claude", "turn_end"));
        let st = State::fold(&log);
        let told = account_resumes(&st, &log, "h", "agent:h/s/", false);
        assert_eq!(told.len(), 1, "{told:?}");
        assert_eq!((told[0].to.as_str(), told[0].kind.as_str()), (c, "RESUME"));
        assert_eq!(told[0].reference, a);
        log.push(ev(
            13,
            (ActorKind::Host, "host:h"),
            Known::MsgSent(told[0].clone()),
        ));
        assert!(account_resumes(&State::fold(&log), &log, "h", "agent:h/s/", false).is_empty());
        assert!(account_resumes(&st, &[], "h", "agent:h/t/", true).is_empty());
    }

    /// A Devin screen: `above` the input box, `input` in it.
    fn devin(above: &str, input: &str) -> String {
        let r = "─".repeat(60);
        format!(
            "{above}\n{r}\n❭ {input}\n{r}\nSWE-2.1 Medium · bypass   Context: 164k / 262k tokens (62%)\n"
        )
    }

    const LIMIT: &str = " ✓ Read lines 1-300 in ./scripts/x.ts\n\n ▲ Something went wrong\n   Reached free model rate limit. Upgrade to Max for higher limits, or switch to a different model. Your limit will reset in 10 minutes (at 15:01 UTC). Send a message to retry\n";

    fn utc(h: u32, m: u32) -> DateTime<Utc> {
        chrono::NaiveDate::from_ymd_opt(2026, 12, 3)
            .unwrap()
            .and_hms_opt(h, m, 0)
            .unwrap()
            .and_utc()
    }

    /// A Codex pane as it shows its usage limit (layout from a live pane; text made generic).
    fn codex(above: &str, input: &str) -> String {
        format!(
            "› [agent-fleet lead→x-1] TASK 7: do the thing (event 01ABC; ack:\n  agent-fleet read)\n\n\n{above}\n\n\n› {input}\n\n  gpt medium · ~/w/x-1 · x-1 · Ready · Context 22% left · 5h 0% left · Main [default]\n  ← for agents · ? for shortcuts      ⚠ 6 warnings · f2 to view\n"
        )
    }

    const CODEX_LIMIT: &str = "■ You’ve hit your usage limit. Upgrade to Pro (https://chatgpt.com/explore/pro), visit https://chatgpt.com/settings/usage to purchase more credits or try again at 9:26 PM.";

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

    #[test]
    fn a_recorded_limit_lifts_at_its_reset_and_a_day_shift_is_the_same_reset() {
        let sig = |signal: &str, detail: Option<&str>| {
            crate::state::signalled(signal, detail, "codex", utc(17, 0))
                .unwrap()
                .program
                .unwrap()
        };
        let quota = sig(
            "quota",
            Some("usage limit resets in 60 minutes (at 18:00 UTC)"),
        );
        assert_eq!(recorded_reset(&quota), utc(18, 0));
        assert_eq!(
            recorded_reset(&sig("quota", Some("usage limit reached"))),
            utc(17, 30)
        );
        assert_eq!(recorded_reset(&sig("rate_limit", None)), utc(17, 5));
        let r = utc(18, 0);
        assert!(same_reset(r, r) && same_reset(r + Duration::days(1), r));
        assert!(same_reset(r + Duration::minutes(1), r));
        assert!(!same_reset(r + Duration::hours(3), r), "a new limit");
    }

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
    fn a_claude_footer_with_a_running_shell_is_background_work() {
        let box_ = "─".repeat(40);
        let screen = |footer: &str| {
            format!("⏺ Started the eval in the background.\n\n{box_}\n❯ \n{box_}\n  {footer}\n")
        };
        for n in ["1 shell", "3 shells", "12 shells"] {
            let f = format!("⏵⏵ bypass permissions on (shift+tab to cycle) · {n} still running");
            assert!(background_shell(&screen(&f)), "{f}");
        }
        assert!(!background_shell(&screen(
            "⏵⏵ bypass permissions on (shift+tab to cycle)"
        )));
        assert!(!background_shell(&screen("· 0 shells still running")));
        // the agent's own prose quoting the phrase is not the footer
        assert!(!background_shell(&format!(
            "⏺ The footer reads 1 shell still running\n\n{box_}\n❯ \n{box_}\n  ? for shortcuts\n"
        )));
    }

    fn agent(state: AgentState, worked: bool) -> Agent {
        let now = Utc::now();
        Agent {
            bg_job: false,
            life: String::new(),
            host: "h".into(),
            kind: Some("devin".into()),
            pane: None,
            state,
            since: now,
            worked: worked.then_some(now),
            finished: None,
            session: String::new(),
            usage: None,
        }
    }

    fn quota_out(until: Option<DateTime<Utc>>) -> Quota {
        Quota {
            windows: vec![crate::event::QuotaWindow {
                name: "5h".into(),
                used_pct: 100.0,
                resets_at: until,
            }],
            plan: None,
            exhausted: true,
            read_at: Utc::now(),
            ts: Utc::now(),
            exhausted_since: Some(Utc::now()),
        }
    }

    fn kind(c: Option<Cause>) -> Option<StuckCause> {
        c.map(|c| c.kind)
    }

    #[test]
    fn agy_spent_reset_ignores_the_claude_gpt_buckets() {
        let now = Utc::now();
        let near = now + Duration::minutes(10);
        let far = now + Duration::hours(4);
        let weekly = now + Duration::hours(30);
        let q = Quota {
            windows: vec![
                crate::event::QuotaWindow {
                    name: "claude/gpt 5h".into(),
                    used_pct: 100.0,
                    resets_at: Some(near),
                },
                crate::event::QuotaWindow {
                    name: "gemini 5h".into(),
                    used_pct: 100.0,
                    resets_at: Some(far),
                },
                crate::event::QuotaWindow {
                    name: "gemini week".into(),
                    used_pct: 100.0,
                    resets_at: Some(weekly),
                },
            ],
            plan: None,
            exhausted: true,
            read_at: now,
            ts: now,
            exhausted_since: Some(now),
        };
        assert_eq!(spent_reset(Some("agy"), Some(&q), now), Some(weekly));
        assert_eq!(spent_reset(Some("devin"), Some(&q), now), Some(near));
    }

    #[test]
    fn every_cause_is_read_off_a_fixture_screen() {
        let now = Utc::now();
        let later = now + Duration::hours(2);
        // quota: the program says so on screen; `agent.quota` only lends `until` —
        // the account being out alone is no cause
        let c = stuck_cause(
            Some("devin"),
            "Quota exhausted — come back later",
            Some(&quota_out(Some(later))),
            now,
        )
        .unwrap();
        assert_eq!((c.kind, c.until), (StuckCause::Quota, Some(later)));
        assert!(stuck_cause(Some("devin"), "", Some(&quota_out(Some(later))), now).is_none());
        // … and its own screen text alone names it too
        let c = stuck_cause(
            Some("devin"),
            "Quota exhausted — come back later",
            None,
            now,
        )
        .unwrap();
        assert_eq!(c.kind, StuckCause::Quota);
        for (prog, screen) in [
            ("devin", "Quota exhausted — come back later"),
            (
                "claude",
                "You've hit your usage limit. Your limit reached resets at 3pm",
            ),
            ("codex", "You have hit your usage limit"),
        ] {
            let c = stuck_cause(Some(prog), screen, None, now).unwrap();
            assert_eq!(c.kind, StuckCause::Quota, "{prog}: {screen}");
        }
        // rate_limit: a short retry window on screen
        let c = stuck_cause(
            Some("devin"),
            "Rate limit reached, resets in ~12 minutes",
            None,
            now,
        )
        .unwrap();
        assert_eq!(c.kind, StuckCause::RateLimit);
        assert_eq!(c.until, Some(now + Duration::minutes(12)));
        let c = stuck_cause(
            Some("claude"),
            "429: rate limit, retry after 30s",
            None,
            now,
        )
        .unwrap();
        assert_eq!(c.kind, StuckCause::RateLimit);
        // unsent: the hint, or a pasted brief in the box
        let c = stuck_cause(Some("devin"), "Press Enter to send queued", None, now).unwrap();
        assert_eq!(c.kind, StuckCause::Unsent);
        let devin_box = "output\n──────────────\n❭ fix the login button\n──────────────\nSWE-2 High · Context: 10,000 / 200,000 tokens (5%)\n";
        let c = stuck_cause(Some("devin"), devin_box, None, now).unwrap();
        assert_eq!(c.kind, StuckCause::Unsent);
        assert_eq!(
            queued_text(devin_box).as_deref(),
            Some("fix the login button")
        );
        // context_full
        let full = "SWE-2 High · Context: 190,000 / 200,000 tokens (95%)\n";
        let c = stuck_cause(Some("devin"), full, None, now).unwrap();
        assert_eq!(c.kind, StuckCause::ContextFull);
        let c = stuck_cause(
            Some("claude"),
            "Context left until auto-compact: 8%",
            None,
            now,
        )
        .unwrap();
        assert_eq!(c.kind, StuckCause::ContextFull);
        let c = stuck_cause(Some("codex"), "8% context left", None, now).unwrap();
        assert_eq!(c.kind, StuckCause::ContextFull);
        // error
        for screen in [
            "Something went wrong. Try again.",
            "Send a message to continue",
            "API Error: 500 Internal Server Error",
        ] {
            let c = stuck_cause(Some("devin"), screen, None, now).unwrap();
            assert_eq!(c.kind, StuckCause::Error, "{screen}");
        }
        // nothing recognized → None; cause_of maps the rest
        assert!(stuck_cause(Some("devin"), "all quiet", None, now).is_none());
        assert_eq!(
            cause_of(
                &State::default(),
                "agent:h/s/a",
                &agent(AgentState::Blocked, false),
                None
            )
            .kind,
            StuckCause::Permission
        );
        // A screen that set `blocked` on its own notice keeps its cause (#310, #335).
        for kind in [StuckCause::RateLimit, StuckCause::Quota] {
            let c = cause_of(
                &State::default(),
                "agent:h/s/a",
                &agent(AgentState::Blocked, true),
                Some(Cause::simple(kind, "the notice")),
            );
            assert_eq!(c.kind, kind);
        }
        assert_eq!(
            cause_of(
                &State::default(),
                "agent:h/s/a",
                &agent(AgentState::Idle, true),
                None
            )
            .kind,
            StuckCause::Waiting
        );
        assert_eq!(
            cause_of(
                &State::default(),
                "agent:h/s/a",
                &agent(AgentState::Idle, false),
                None
            )
            .kind,
            StuckCause::Unknown
        );
        assert_eq!(
            cause_of(
                &State::default(),
                "agent:h/s/a",
                &agent(AgentState::Working, true),
                None
            )
            .kind,
            StuckCause::Unknown
        );
    }

    #[test]
    fn signals_come_from_chrome_lines_never_the_agents_prose() {
        let now = Utc::now();
        // The agent's own prose and tool output (`⏺`, `│`, `⎿`, `•` lines) can quote a
        // banner without the program meaning it — none of these is a cause.
        for (prog, screen) in [
            (
                "claude",
                "⏺ I updated the React context so it follows the auth flow.",
            ),
            ("claude", "⏺ The context now allows a null user"),
            ("claude", "⏺ See the context handling at line 120"),
            ("codex", "• 100% context left · ? for shortcuts"),
            ("codex", "• 96% context left"),
            ("claude", "⏺ Added a usage limit check"),
            ("devin", "⏺ the \"Quota exhausted\" banner"),
            ("claude", "⏺ Added rate limit middleware"),
            ("devin", "⏺ Fixed the API error toast"),
            ("devin", "⏺ shows \"Something went wrong\""),
            ("claude", "  ⎿  Something went wrong"),
            ("devin", "│ usage limit"),
            ("devin", "git reset in 3 steps"),
        ] {
            assert!(
                stuck_cause(Some(prog), screen, None, now).is_none(),
                "{prog}: {screen}"
            );
        }
        // And the real chrome lines still classify.
        assert_eq!(
            kind(stuck_cause(Some("codex"), "8% context left", None, now)),
            Some(StuckCause::ContextFull)
        );
        assert_eq!(
            kind(stuck_cause(
                Some("claude"),
                "Context left until auto-compact: 8%",
                None,
                now
            )),
            Some(StuckCause::ContextFull)
        );
        // A codex count-down footer is not full at 96 or 100.
        assert!(stuck_cause(Some("codex"), "96% context left", None, now).is_none());
        assert!(
            stuck_cause(
                Some("codex"),
                "100% context left · ? for shortcuts",
                None,
                now
            )
            .is_none()
        );
    }

    #[test]
    fn prose_blocks_and_replies_carry_no_signal() {
        let now = Utc::now();
        // A signal quoted in a wrapped reply, a continuation line, a printed file or
        // a Devin reply is the agent talking — never the program's state.
        for (prog, screen) in [
            ("claude", "⏺ This change enforces a\n  usage limit per user"),
            ("claude", "⏺ Summary:\n  - Added rate limit middleware"),
            (
                "claude",
                "⏺ The client now retries on\n  API error responses",
            ),
            (
                "codex",
                "• The endpoint now returns\n  \"rate limit exceeded, retry after 30s\"",
            ),
            (
                "claude",
                "⏺ Read(src/rl.ts)\n  ⎿  Read 3 lines\n     export const RL = \"Rate limit reached\"",
            ),
            (
                "devin",
                " I added a Quota exhausted banner to the settings page.",
            ),
            (
                "devin",
                " The form now shows Something went wrong when the request fails.",
            ),
        ] {
            assert!(
                stuck_cause(Some(prog), screen, None, now).is_none(),
                "{prog}: {screen}"
            );
        }
        // a hard-wrapped continuation resumes at column 0 — still inside its block
        for (prog, screen) in [
            ("claude", "⏺ this change adds a\nusage limit per user"),
            ("codex", "• the endpoint returns\nrate limit exceeded"),
            (
                "devin",
                "I added a Quota exhausted banner to the settings page.",
            ),
            (
                "devin",
                "The form now shows Something went wrong when the request fails.",
            ),
        ] {
            assert!(
                stuck_cause(Some(prog), screen, None, now).is_none(),
                "{prog}: {screen}"
            );
        }
        // and a real notice — Devin's `▲ Quota exhausted` alert, icon and title —
        // still lands, indented or not, inside a block or after a blank line
        for (screen, want) in [
            (" ▲ Quota exhausted", StuckCause::Quota),
            ("▲ Quota exhausted", StuckCause::Quota),
            (" [X] Quota exhausted", StuckCause::Quota),
            ("⏺ done\n ▲ Usage limit reached", StuckCause::Quota),
            (" ⏺ done\n\n ✗ Something went wrong", StuckCause::Error),
        ] {
            assert_eq!(
                kind(stuck_cause(Some("devin"), screen, None, now)),
                Some(want),
                "{screen}"
            );
        }
    }

    #[test]
    fn the_screen_decides_and_unsent_trumps_noise() {
        let now = Utc::now();
        let c = stuck_cause(
            Some("devin"),
            "Press Enter to send queued\nresets in 3 min",
            Some(&quota_out(None)),
            now,
        )
        .unwrap();
        assert_eq!(c.kind, StuckCause::Unsent);
        let c = stuck_cause(
            Some("devin"),
            "resets in 3 min\nPress Enter to send queued",
            None,
            now,
        )
        .unwrap();
        assert_eq!(c.kind, StuckCause::Unsent);
        assert_eq!(
            kind(stuck_cause(Some("claude"), "usage limit", None, now)),
            Some(StuckCause::Quota)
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

    fn cause(k: StuckCause, until: Option<DateTime<Utc>>) -> Cause {
        Cause {
            kind: k,
            detail: "d".into(),
            until,
        }
    }

    fn near_q(now: DateTime<Utc>) -> Cause {
        cause(StuckCause::Quota, Some(now + Duration::minutes(10)))
    }

    fn state_with_lead() -> State {
        let mut s = State::default();
        for (id, level, lead) in [
            ("agent:h/s/a", Level::Implementer, Some("agent:h/s/lead")),
            ("agent:h/s/lead", Level::DomainLead, Some("agent:h/s/root")),
            ("agent:h/s/root", Level::RootCoordinator, None),
        ] {
            s.roles.insert(
                id.into(),
                crate::state::Role {
                    level,
                    lead: lead.map(Into::into),
                    domain: None,
                    by: "agent:h/s/x".into(),
                    since: Utc::now(),
                },
            );
        }
        s
    }

    /// The host's record never replaces what the program said: once the hold ends, the
    /// signalled cause is back.
    #[test]
    fn a_held_record_does_not_swallow_the_programs_signal() {
        let now = Utc::now();
        let a = agent(AgentState::Idle, true);
        let id = "agent:h/s/a";
        let mut s = State::default();
        let mut stop =
            crate::state::signalled("error", Some("boom"), "claude", now + Duration::hours(1))
                .unwrap();
        stop.cause = crate::state::EpisodeCause::Held;
        stop.detail = "held".into();
        stop.recorded = true;
        s.episodes.insert(id.into(), stop);
        let c = signal_cause(&s, id, &a, now).expect("the signal stands");
        assert_eq!(c.kind, StuckCause::Error);
        assert!(c.detail.contains("boom"), "{}", c.detail);
    }

    /// Giving up on a failed tell does not give up the `continue` that was never tried.
    #[test]
    fn a_twice_failed_rate_limit_tell_still_continues() {
        let now = Utc::now();
        let s = state_with_lead();
        let a = agent(AgentState::Idle, true);
        let c = |now| Ctx {
            s: &s,
            id: "agent:h/s/a",
            a: &a,
            hint: "",
            now,
            handoff: None,
        };
        let rl = cause(StuckCause::RateLimit, Some(now + Duration::minutes(5)));
        let mut ep = Episode::default();
        let ep = ep.for_cause(&a, a.since, StuckCause::RateLimit);
        for _ in 0..2 {
            let act = step(&c(now), &rl, ep).expect("tell");
            ep.resolve(&act, false);
        }
        let notice = step(&c(now), &rl, ep).expect("notice");
        assert!(
            matches!(&notice, Act::Tell { kind, .. } if kind == "RATE_LIMIT_FAILED"),
            "{notice:?}"
        );
        ep.resolve(&notice, true);
        let later = now + Duration::minutes(6);
        assert!(matches!(step(&c(later), &rl, ep), Some(Act::Continue)));
    }

    /// `step`, with the act landing — what `check` does when the write succeeds.
    fn go(c: &Ctx, cause: &Cause, ep: &mut Episode) -> Option<Act> {
        let act = step(c, cause, ep);
        if let Some(act) = &act {
            ep.resolve(act, true);
        }
        act
    }

    /// A failed act is retried once, then the lead hears of the failure once.
    #[test]
    fn a_failed_act_is_retried_once_and_then_told() {
        let now = Utc::now();
        let s = state_with_lead();
        let a = agent(AgentState::Idle, true);
        let c = Ctx {
            s: &s,
            id: "agent:h/s/a",
            a: &a,
            hint: "",
            now,
            handoff: Some("haiku"),
        };
        let far = cause(StuckCause::Quota, Some(now + Duration::hours(2)));
        let mut ep = Episode::default();
        let ep = ep.for_cause(&a, a.since, StuckCause::Quota);
        for _ in 0..2 {
            let act = step(&c, &far, ep).expect("handoff");
            assert!(matches!(act, Act::Handoff { .. }), "{act:?}");
            assert!(step(&c, &far, ep).is_none(), "in flight");
            ep.resolve(&act, false);
        }
        let act = step(&c, &far, ep).expect("the failure is told");
        assert!(matches!(&act, Act::Tell { text, .. } if text.contains("failed twice")));
        ep.resolve(&act, true);
        assert!(step(&c, &far, ep).is_none());
        // Another incarnation of the same agent is another episode.
        let mut next = a.clone();
        next.session = "up2".into();
        let ep = ep.for_cause(&next, a.since, StuckCause::Quota);
        assert!(step(&c, &far, ep).is_some());
    }

    /// Nobody to tell: the act stays owed instead of counting as done.
    #[test]
    fn an_act_with_nobody_to_tell_stays_owed() {
        let now = Utc::now();
        let a = agent(AgentState::Idle, true);
        let alone = State::default();
        let led = state_with_lead();
        let q = cause(StuckCause::Question, None);
        let ctx = |s| Ctx {
            s,
            id: "agent:h/s/a",
            a: &a,
            hint: "",
            now,
            handoff: None,
        };
        let mut ep = Episode::default();
        let ep = ep.for_cause(&a, a.since, StuckCause::Question);
        assert!(step(&ctx(&alone), &q, ep).is_none());
        assert!(matches!(step(&ctx(&led), &q, ep), Some(Act::Tell { .. })));
    }

    #[test]
    fn the_policy_acts_once_per_episode_per_cause() {
        let now = Utc::now();
        let s = state_with_lead();
        let a = agent(AgentState::Idle, true);
        let id = "agent:h/s/a";
        let ctx = |hint: &'static str, now, handoff: Option<&'static str>| Ctx {
            s: &s,
            id,
            a: &a,
            hint,
            now,
            handoff,
        };
        let mut ep = Episode::default();
        let ep = ep.for_cause(&a, a.since, StuckCause::Quota);
        // far-out quota with an on_quota target that has quota → handoff
        let far = cause(StuckCause::Quota, Some(now + Duration::hours(2)));
        assert!(matches!(
            go(&ctx("", now, Some("haiku")), &far, ep),
            Some(Act::Handoff { .. })
        ));
        // a second pass in the same episode does nothing
        assert!(go(&ctx("", now, Some("haiku")), &far, ep).is_none());
        // no vetted target → tell the lead, never hand off
        let mut ep2 = Episode::default();
        let ep2 = ep2.for_cause(&a, a.since, StuckCause::Quota);
        match go(&ctx("", now, None), &far, ep2) {
            Some(Act::Tell { to, kind, text }) => {
                assert_eq!((to.as_str(), kind.as_str()), ("agent:h/s/lead", "QUOTA"));
                assert!(text.contains("out of quota until"), "{text}");
            }
            x => panic!("{x:?} is no tell"),
        }
        // an unknown reset is not "far" — a tell even with a vetted target
        let mut ep2c = Episode::default();
        let ep2c = ep2c.for_cause(&a, a.since, StuckCause::Quota);
        match go(
            &ctx("", now, Some("haiku")),
            &cause(StuckCause::Quota, None),
            ep2c,
        ) {
            Some(Act::Tell { text, .. }) => {
                assert!(text.contains("an unknown time"), "{text}")
            }
            x => panic!("{x:?} is no tell"),
        }
        // a near reset → tell, even with a vetted target
        let mut ep2b = Episode::default();
        let ep2b = ep2b.for_cause(&a, a.since, StuckCause::Quota);
        assert!(matches!(
            go(&ctx("", now, Some("haiku")), &near_q(now), ep2b),
            Some(Act::Tell { .. })
        ));
        // quota near: one tell, no continue ever
        let mut ep3 = Episode::default();
        let ep3 = ep3.for_cause(&a, a.since, StuckCause::Quota);
        let near = cause(StuckCause::Quota, Some(now + Duration::minutes(10)));
        assert!(matches!(
            go(&ctx("", now, None), &near, ep3),
            Some(Act::Tell { .. })
        ));
        let past = now + Duration::minutes(11);
        assert!(go(&ctx("", past, None), &near, ep3).is_none());
        // rate limit: one tell naming the reset before until, continue once after
        let mut ep4 = Episode::default();
        let ep4 = ep4.for_cause(&a, a.since, StuckCause::RateLimit);
        let rl = cause(StuckCause::RateLimit, Some(now + Duration::minutes(5)));
        match go(&ctx("", now, None), &rl, ep4) {
            Some(Act::Tell { kind, text, .. }) => {
                assert_eq!(kind, "RATE_LIMIT");
                assert!(text.contains("rate limited until"), "{text}");
            }
            _ => panic!("no tell before the reset"),
        }
        assert!(go(&ctx("", now, None), &rl, ep4).is_none());
        let later = now + Duration::minutes(6);
        assert!(matches!(
            go(&ctx("", later, None), &rl, ep4),
            Some(Act::Continue)
        ));
        assert!(go(&ctx("", later, None), &rl, ep4).is_none());
        // an unknown rate-limit wait defaults to 5 min — the caller sets `until`
        // error, question, context_full, unsent: one tell each, never a keystroke,
        // never a handoff — even with a target on the context
        for k in [
            StuckCause::Error,
            StuckCause::Question,
            StuckCause::ContextFull,
            StuckCause::Unsent,
        ] {
            let mut e = Episode::default();
            let e = e.for_cause(&a, a.since, k);
            match go(&ctx("", now, Some("haiku")), &cause(k, None), e) {
                Some(Act::Tell { kind, .. }) => assert_eq!(kind, k.name().to_uppercase()),
                x => panic!("{k:?}: {x:?} is no tell"),
            }
            assert!(go(&ctx("", now, Some("haiku")), &cause(k, None), e).is_none());
        }
        // the tell carries the screen hint when it differs
        let mut e = Episode::default();
        let e = e.for_cause(&a, a.since, StuckCause::Question);
        match go(
            &ctx(" · screen hints a quota line", now, None),
            &cause(StuckCause::Question, None),
            e,
        ) {
            Some(Act::Tell { text, .. }) => assert!(text.contains("screen hints"), "{text}"),
            x => panic!("{x:?} is no tell"),
        }
        // permission/waiting/unknown never act — the stalled/hung push covers them
        for k in [
            StuckCause::Permission,
            StuckCause::Waiting,
            StuckCause::Unknown,
        ] {
            let mut e = Episode::default();
            let e = e.for_cause(&a, a.since, k);
            assert!(go(&ctx("", now, None), &cause(k, None), e).is_none());
        }
    }

    #[test]
    fn held_and_resource_beat_the_screen_and_the_resource_wait_can_be_overdue() {
        let now = Utc::now();
        let mut s = state_with_lead();
        let id = "agent:h/s/a";
        let a = agent(AgentState::Idle, true);
        // a held task: the cause is held whatever the screen says
        s.tasks.insert(
            "task:p/1".into(),
            crate::state::task_for_test("p", "t", TaskState::Working, Some(id.into()), now),
        );
        s.blockers.insert(
            "b1".into(),
            crate::state::Blocker {
                task: Some("task:p/1".into()),
                what: "ships with the next release".into(),
                owner: None,
                unblocks_when: None,
                wake_at: None,
                pid: None,
                started: None,
                by: "agent:h/s/x".into(),
                since: now,
            },
        );
        let detected = Some(Cause::simple(StuckCause::Error, "e"));
        assert_eq!(cause_of(&s, id, &a, detected).kind, StuckCause::Held);
        let mut ep = Episode::default();
        let ep = ep.for_cause(&a, a.since, StuckCause::Held);
        let hc = cause(StuckCause::Held, None);
        assert!(
            go(
                &Ctx {
                    s: &s,
                    id,
                    a: &a,
                    hint: "",
                    now,
                    handoff: None
                },
                &hc,
                ep
            )
            .is_none()
        );
        // a resource wait: cause resource; the tell fires only when overdue
        let mut s2 = state_with_lead();
        s2.worktrees.insert(
            "h:/w/a".into(),
            crate::state::Worktree {
                state: crate::event::WorktreeState {
                    host: "h".into(),
                    path: "/w/a".into(),
                    repo: "/r".into(),
                    branch: None,
                    head: "x".into(),
                    unpushed: 0,
                    dirty: 0,
                    files: vec![],
                    last_commit: now,
                    in_main: false,
                    herdr: false,
                    dirty_submodules: 0,
                },
                since: now,
                orphaned: None,
            },
        );
        s2.resources.insert(
            "h:sim".into(),
            crate::state::Resource {
                host: "h".into(),
                resource: "sim".into(),
                holder: Some(crate::state::Hold {
                    pid: 1,
                    started: None,
                    cwd: Some("/w/other".into()),
                    scope: Some("e2e, ~21m".into()),
                    since: now - Duration::minutes(30),
                }),
                waiting: vec![crate::state::Hold {
                    pid: 2,
                    started: None,
                    cwd: Some("/w/a".into()),
                    scope: None,
                    since: now - Duration::minutes(10),
                }],
            },
        );
        let mut aq = agent(AgentState::Working, true);
        aq.usage = Some(crate::state::Usage {
            rss_kb: None,
            cpu_pct: Some(0),
            procs: None,
            cwd: Some("/w/a".into()),
            ts: now,
        });
        let c = cause_of(&s2, id, &aq, None);
        assert_eq!(c.kind, StuckCause::Resource);
        assert!(c.detail.contains("waiting for sim"), "{}", c.detail);
        let mut ep2 = Episode::default();
        let ep2 = ep2.for_cause(&aq, aq.since, StuckCause::Resource);
        let rc = cause(StuckCause::Resource, None);
        // 10 min in behind a ~21m ETA: not overdue
        assert!(
            go(
                &Ctx {
                    s: &s2,
                    id,
                    a: &aq,
                    hint: "",
                    now,
                    handoff: None
                },
                &rc,
                ep2
            )
            .is_none()
        );
        // past 2× the ETA: one tell to the lead
        let later = now + Duration::minutes(40);
        let x = go(
            &Ctx {
                s: &s2,
                id,
                a: &aq,
                hint: "",
                now: later,
                handoff: None,
            },
            &rc,
            ep2,
        );
        assert!(matches!(x, Some(Act::Tell { .. })), "{x:?}");
        assert!(
            go(
                &Ctx {
                    s: &s2,
                    id,
                    a: &aq,
                    hint: "",
                    now: later,
                    handoff: None
                },
                &rc,
                ep2
            )
            .is_none()
        );
    }

    #[test]
    fn a_signal_acts_only_in_its_own_turn() {
        let now = Utc::now();
        let mut s = state_with_lead();
        let id = "agent:h/s/a";
        let sig = |s: &mut State, since: DateTime<Utc>| {
            s.episodes.insert(
                id.into(),
                crate::state::signalled("rate_limit", None, "claude", since).unwrap(),
            );
        };
        // The agent worked AFTER the signal arrived — a replayed event, not this turn's.
        let mut a = agent(AgentState::Idle, false);
        a.kind = Some("claude".into());
        a.worked = Some(now - Duration::minutes(5));
        a.since = now - Duration::minutes(2);
        sig(&mut s, now - Duration::minutes(10));
        assert!(signal_cause(&s, id, &a, now).is_none());
        assert_eq!(
            cause_of(&s, id, &a, None).kind,
            StuckCause::Waiting,
            "a stale rate_limit is no cause, and no continue"
        );
        // A signal at or after the last working stretch still names the cause.
        sig(&mut s, now - Duration::minutes(4));
        assert_eq!(
            kind(signal_cause(&s, id, &a, now)),
            Some(StuckCause::RateLimit)
        );
    }

    #[test]
    fn devins_quota_cause_needs_the_episode_to_start_inside_the_outage() {
        let now = Utc::now();
        let id = "agent:h/s/a";
        let t_out = now - Duration::minutes(30);
        let mut s = state_with_lead();
        s.quotas.insert(
            "h:devin".into(),
            Quota {
                windows: vec![],
                plan: None,
                exhausted: true,
                read_at: now,
                ts: t_out,
                exhausted_since: Some(t_out),
            },
        );
        // Idle since BEFORE the account ran out: just idle — waiting, not quota.
        let mut a = agent(AgentState::Idle, true);
        a.since = t_out - Duration::minutes(10);
        assert!(signal_cause(&s, id, &a, now).is_none());
        assert_eq!(cause_of(&s, id, &a, None).kind, StuckCause::Waiting);
        // Idle since after the outage began: the quota cause.
        a.since = t_out + Duration::minutes(5);
        assert_eq!(kind(signal_cause(&s, id, &a, now)), Some(StuckCause::Quota));
        // But a finished task is never a quota handoff — the work is done.
        s.tasks.insert(
            "task:p/1".into(),
            crate::state::task_for_test(
                "p",
                "t",
                TaskState::Completed,
                Some(id.into()),
                t_out + Duration::minutes(5),
            ),
        );
        assert!(signal_cause(&s, id, &a, now).is_none());
        assert_eq!(cause_of(&s, id, &a, None).kind, StuckCause::Waiting);
    }

    impl std::fmt::Debug for Act {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            match self {
                Self::Continue => write!(f, "Continue"),
                Self::Tell { kind, .. } => write!(f, "Tell({kind})"),
                Self::Handoff { to, .. } => write!(f, "Handoff({to})"),
            }
        }
    }

    /// Antigravity CLI (`agy` 1.3.6) screens captured from a live herdr pane: its idle and
    /// working chrome names no stuck cause. It checkpoints its own context, so it has no
    /// context footer to read.
    #[test]
    fn agy_idle_and_working_screens_are_not_stuck() {
        let rule = "─".repeat(60);
        let footer = "? for shortcuts            Gemini 3.8 Flash · high";
        let idle = format!("Antigravity CLI 1.3.6\n\n{rule}\n>\n{rule}\n{footer}\n");
        let working = format!(
            "{rule}\n> Count from 1 to 40\n⣽  Generating...\n{rule}\n>\n{rule}\nesc to cancel            Gemini 3.8 Flash · high\n"
        );
        let now = Utc::now();
        for screen in [idle, working] {
            assert!(
                stuck_cause(Some("agy"), &screen, None, now).is_none(),
                "{screen}"
            );
        }
    }

    #[test]
    fn a_done_or_worked_or_finished_agent_is_never_handed_off() {
        let c = cfg(CFG).unwrap();
        let prof = c.profiles["devin"].clone();
        let mk = |state: &mut State, st: AgentState| {
            let r = req(None);
            state.agents.insert(
                r.agent.clone(),
                crate::state::Agent {
                    bg_job: false,
                    life: String::new(),
                    host: "h".into(),
                    kind: Some("devin".into()),
                    pane: None,
                    state: st,
                    since: Utc::now(),
                    worked: None,
                    finished: None,
                    session: String::new(),
                    usage: None,
                },
            );
            crate::state::Spawn::requested(
                r,
                "agent:h/s/me".into(),
                "p".into(),
                Utc::now() - chrono::Duration::hours(1),
            )
            .with_answer_for_test(
                Some(SpawnResult {
                    branch: None,
                    agent: "agent:h/s/dv-7".into(),
                    ok: true,
                    pane: Some("w:1".into()),
                    worktree: Some("/w".into()),
                    error: None,
                }),
                Some(Utc::now() - chrono::Duration::minutes(30)),
            )
        };
        let mut s = State::default();
        s.quotas.insert(
            "h:devin".into(),
            crate::state::Quota {
                windows: vec![],
                plan: None,
                exhausted: true,
                read_at: Utc::now(),
                ts: Utc::now(),
                exhausted_since: Some(Utc::now()),
            },
        );
        let sp = mk(&mut s, AgentState::Done);
        let a = s.agents["agent:h/s/dv-7"].clone();
        assert_eq!(
            never_started(&s, &[], &a, &sp, &prof, "h", Utc::now()),
            None,
            "a Done agent is never reported"
        );
        // idle, never worked, quota out → the quota cause
        s.agents.get_mut("agent:h/s/dv-7").unwrap().state = AgentState::Idle;
        let a = s.agents["agent:h/s/dv-7"].clone();
        let (kind, _, why) = never_started(&s, &[], &a, &sp, &prof, "h", Utc::now()).unwrap();
        assert_eq!(kind, StuckCause::Quota, "{why}");
        assert!(why.contains("quota"), "{why}");
        // … unless the agent was already stopped when the account ran out: then the
        // outage explains nothing and the plain never-started report stands
        s.quotas.get_mut("h:devin").unwrap().exhausted_since =
            Some(Utc::now() + chrono::Duration::minutes(1));
        let (kind, _, why) = never_started(&s, &[], &a, &sp, &prof, "h", Utc::now()).unwrap();
        assert_eq!(kind, StuckCause::Unknown, "{why}");
        assert!(why.contains("never reached working"), "{why}");
        s.quotas.get_mut("h:devin").unwrap().exhausted_since = Some(Utc::now());
        // an agent that ever reached working is never reported — even via agent.up
        let up = Envelope::new(
            actor(),
            "p",
            Known::AgentUp(AgentUp {
                agent: "agent:h/s/dv-7".into(),
                host: "h".into(),
                kind: None,
                state: AgentState::Working,
                pane: None,
            }),
        )
        .into_event();
        assert_eq!(
            never_started(&s, &[up], &a, &sp, &prof, "h", Utc::now()),
            None
        );
        // a completed task is never reported
        s.tasks.insert(
            crate::state::task_id("o/r", 7),
            crate::state::task_for_test("r", "t", TaskState::Completed, None, Utc::now()),
        );
        assert_eq!(
            never_started(&s, &[], &a, &sp, &prof, "h", Utc::now()),
            None,
            "a finished task is never reported"
        );
        s.tasks.clear();
        s.quotas.clear();
        let (kind, _, why) = never_started(&s, &[], &a, &sp, &prof, "h", Utc::now()).unwrap();
        assert_eq!(kind, StuckCause::Unknown, "{why}");
        assert!(why.contains("never reached working"), "{why}");
        // An adopted agent's record began when it was adopted: it says nothing of its start.
        let mut adopted = sp.clone();
        adopted.adopted = true;
        assert_eq!(
            never_started(&s, &[], &a, &adopted, &prof, "h", Utc::now()),
            None,
            "adopted"
        );
        // a.worked set (kept across a host re-up) counts as reached working, events or not
        let mut a2 = a.clone();
        a2.worked = Some(Utc::now() - chrono::Duration::minutes(3));
        assert_eq!(
            never_started(&s, &[], &a2, &sp, &prof, "h", Utc::now()),
            None,
            "an agent that ever worked is never reported"
        );
    }

    /// A working-40m agent at 0% CPU, with `lead` optional.
    fn hung_state(lead: Option<&str>) -> State {
        let mut s = stalled_state(lead);
        let a = s.agents.get_mut("agent:h/s/a").unwrap();
        a.state = AgentState::Working;
        a.since = Utc::now() - chrono::Duration::minutes(40);
        a.usage = Some(crate::state::Usage {
            rss_kb: Some(1024),
            cpu_pct: Some(0),
            procs: Some(1),
            cwd: None,
            ts: Utc::now(),
        });
        s.episodes.get_mut("agent:h/s/a").unwrap().cause = crate::state::EpisodeCause::Unknown;
        if let Some(crate::stall::Ladder::Classified { cause, .. }) =
            s.stalls.get_mut("agent:h/s/a")
        {
            *cause = crate::event::StuckCause::Unknown;
        }
        s.hung.insert(
            "h:9".into(),
            crate::event::ProcessHung {
                host: "h".into(),
                pid: 9,
                pids: vec![],
                agent: Some("agent:h/s/a".into()),
                command: None,
                started: None,
                evidence: None,
                since: None,
                checked: Some(Utc::now()),
                notice: None,
            },
        );
        s
    }

    /// An up root-coordinator — the fallback a leadless stuck agent is reported to.
    fn up_root(s: &mut State) {
        s.agents.insert(
            "agent:h/s/root".into(),
            crate::state::Agent {
                bg_job: false,
                life: String::new(),
                host: "h".into(),
                kind: Some("devin".into()),
                pane: None,
                state: AgentState::Working,
                since: Utc::now(),
                worked: Some(Utc::now()),
                finished: None,
                session: String::new(),
                usage: None,
            },
        );
        s.roles.insert(
            "agent:h/s/root".into(),
            crate::state::Role {
                level: Level::RootCoordinator,
                lead: None,
                domain: None,
                by: "agent:h/s/x".into(),
                since: Utc::now(),
            },
        );
    }

    /// #460: an agent stopped on its account gets exactly its ACCOUNT tell: no STALLED push,
    /// also when herdr shows it `blocked` or every task it owns is closed.
    #[tokio::test]
    async fn an_agent_stopped_on_its_account_gets_only_its_account_tell() {
        for case in ["idle", "blocked", "closed", "resource"] {
            let dir = tempfile::tempdir().unwrap();
            let (host, _stub) = run(dir.path(), &[]).await;
            let mut s = stalled_state(Some("agent:h/s/lead"));
            let a = s.agents.get_mut("agent:h/s/a").unwrap();
            a.kind = Some("claude".into());
            if case == "blocked" {
                a.state = AgentState::Blocked;
            }
            s.episodes.insert(
                "agent:h/s/a".into(),
                crate::state::signalled(
                    "account",
                    Some("authentication_failed"),
                    "claude",
                    Utc::now() - chrono::Duration::minutes(20),
                )
                .unwrap(),
            );
            if case == "closed" {
                s.tasks.insert(
                    "t1".into(),
                    crate::state::task_for_test(
                        "p",
                        "T",
                        crate::event::TaskState::Completed,
                        Some("agent:h/s/a".into()),
                        Utc::now() - chrono::Duration::hours(1),
                    ),
                );
            }
            if case == "resource" {
                // Its worktree holds a resource: a resource wait, were the login not broken.
                let now = Utc::now();
                s.agents.get_mut("agent:h/s/a").unwrap().usage = Some(crate::state::Usage {
                    rss_kb: None,
                    cpu_pct: None,
                    procs: None,
                    cwd: Some("/w/a".into()),
                    ts: now,
                });
                s.worktrees.insert(
                    crate::state::worktree_key("h", "/w/a"),
                    crate::state::Worktree {
                        state: crate::event::WorktreeState {
                            host: "h".into(),
                            path: "/w/a".into(),
                            repo: "/r/main".into(),
                            branch: Some("b".into()),
                            head: "abc".into(),
                            unpushed: 0,
                            dirty: 0,
                            files: vec![],
                            last_commit: now,
                            in_main: false,
                            herdr: false,
                            dirty_submodules: 0,
                        },
                        since: now - chrono::Duration::minutes(40),
                        orphaned: None,
                    },
                );
                s.resources.insert(
                    "h:sim".into(),
                    crate::state::Resource {
                        host: "h".into(),
                        resource: "sim".into(),
                        holder: Some(crate::state::Hold {
                            pid: 9,
                            started: None,
                            cwd: Some("/w/a".into()),
                            scope: None,
                            since: now,
                        }),
                        waiting: vec![],
                    },
                );
                assert!(crate::doctor::resource_wait(&s, &s.agents["agent:h/s/a"]).is_some());
            }
            stuck(&host, &s, &[], &mut crate::stuck::Seen::default()).await;
            let kinds: Vec<String> = msgs(&host).into_iter().map(|m| m.kind).collect();
            assert_eq!(kinds, ["ACCOUNT"], "{case}");
        }
    }

    /// #457: an implementer worn out by 3 compactions is handed to a fresh session of its own
    /// profile (`<name>-2`, same worktree) under --stuck-act, and its lead is asked
    /// (`HANDOFF?`) without it, and for an adopted one (#1430).
    #[tokio::test]
    async fn a_worn_out_implementer_goes_to_a_fresh_session_of_its_profile() {
        for (act, adopted) in [(true, false), (false, false), (true, true)] {
            let dir = tempfile::tempdir().unwrap();
            let co = checkout(dir.path());
            std::fs::write(
                co.join(".agent-fleet/fleet.toml"),
                "session = \"s\"\nbrief = \"b.md\"\n[profiles.cl]\nkind = \"claude\"\nprefix = \"cl-\"\n[[rules]]\nprofile = \"cl\"\n",
            )
            .unwrap();
            std::fs::write(co.join(".agent-fleet/b.md"), "do it").unwrap();
            let (host, _stub) = run_with(dir.path(), &[], act).await;
            let mut s = stalled_state(Some("agent:h/s/lead"));
            s.agents.get_mut("agent:h/s/a").unwrap().kind = Some("claude".into());
            let mut r = req(None);
            r.agent = "agent:h/s/a".into();
            r.name = "cl-a".into();
            r.profile = "cl".into();
            r.issue = None;
            r.worktree = Some(co.to_string_lossy().into_owned()); // live: a gone tree is refused (#779)
            s.apply(&Envelope::new(actor(), "p", Known::SpawnRequested(Box::new(r))).into_event());
            for sp in s.spawns.values_mut() {
                sp.adopted = adopted;
            }
            s.compactions.insert(
                "agent:h/s/a".into(),
                crate::state::Compactions {
                    count: 3,
                    last: Utc::now() - chrono::Duration::minutes(10),
                },
            );
            let mut seen = crate::stuck::Seen::default();
            stuck(&host, &s, &[], &mut seen).await;
            let all = host.replica.lock().unwrap().all().unwrap();
            let handed: Vec<_> = all
                .iter()
                .filter_map(|e| match &e.body {
                    Body::Known(Known::SpawnRequested(r)) if r.replaces.is_some() => {
                        Some(r.clone())
                    }
                    _ => None,
                })
                .collect();
            let asked: Vec<_> = msgs(&host)
                .into_iter()
                .filter(|m| m.kind == "HANDOFF?")
                .collect();
            if act && !adopted {
                assert_eq!(handed.len(), 1, "{handed:?}");
                assert_eq!(handed[0].name, "cl-a-2");
                // The old wire shape: an old peer refuses a new field or a spawn id (#640).
                assert_eq!(handed[0].replaces.as_deref(), Some("agent:h/s/a"));
                assert_eq!(handed[0].handoff, None);
                assert_eq!(
                    handed[0].worktree,
                    Some(crate::scan::real(&co.to_string_lossy()))
                );
                assert!(
                    handed[0].why.contains("compacted 3 times"),
                    "{}",
                    handed[0].why
                );
                assert!(asked.is_empty());
            } else {
                assert!(handed.is_empty(), "{handed:?}");
                assert_eq!(asked.len(), 1);
                assert_eq!(asked[0].to, "agent:h/s/lead");
                assert_eq!(
                    asked[0].text.contains("started by hand"),
                    adopted,
                    "{}",
                    asked[0].text
                );
            }
        }
    }

    /// #1430: the host never hands an adopted lead over, so its ROTATE does not say it will.
    #[test]
    fn a_rotate_tell_promises_a_handover_only_to_a_lead_the_fleet_started() {
        let mut s = stalled_state(None);
        let mut r = req(None);
        r.agent = "agent:h/s/a".into();
        r.name = "cl-a".into();
        s.apply(&Envelope::new(actor(), "p", Known::SpawnRequested(Box::new(r))).into_event());
        for adopted in [false, true] {
            for sp in s.spawns.values_mut() {
                sp.adopted = adopted;
            }
            let m = rotate_tell(&s, "agent:h/s/a", 160_000, "cs1", 150_000);
            assert!(m.text.contains("agent-fleet handoff cl-a"), "{}", m.text);
            assert_eq!(
                m.text.contains("your host hands you over itself"),
                !adopted,
                "{}",
                m.text
            );
        }
    }

    #[tokio::test]
    async fn an_agy_quota_signal_hands_off_without_the_stall_grace() {
        quota_hands_off(
            "agy",
            AgentState::Idle,
            "RESOURCE_EXHAUSTED: Individual quota reached. Resets in 4h2m29s.",
        )
        .await;
    }

    #[tokio::test]
    async fn a_codex_at_its_usage_limit_hands_off_without_the_stall_grace() {
        // #335: the host blocks the pane on its notice and writes this signal.
        quota_hands_off(
            "codex",
            AgentState::Blocked,
            "usage limit resets in 183 minutes (at 20:26 UTC)",
        )
        .await;
    }

    async fn quota_hands_off(kind: &str, state: AgentState, detail: &str) {
        let dir = tempfile::tempdir().unwrap();
        let co = checkout(dir.path());
        std::fs::write(
            co.join(".agent-fleet/fleet.toml"),
            format!("session = \"s\"\nbrief = \"b.md\"\n[profiles.ag]\nkind = \"{kind}\"\non_quota = \"dv\"\nprefix = \"ag-\"\n[profiles.dv]\nkind = \"devin\"\nprefix = \"dv-\"\n[[rules]]\nprofile = \"ag\"\n"),
        )
        .unwrap();
        std::fs::write(co.join(".agent-fleet/b.md"), "do it").unwrap();
        let (host, _stub) = run_act(dir.path(), &[]).await;
        let mut s = stalled_state(Some("agent:h/s/lead"));
        {
            let a = s.agents.get_mut("agent:h/s/a").unwrap();
            a.kind = Some(kind.into());
            a.state = state;
            // Freshly stopped: without the exception the stall grace would defer every action.
            a.since = Utc::now() - chrono::Duration::minutes(1);
        }
        s.episodes.clear();
        s.episodes.insert(
            "agent:h/s/a".into(),
            crate::state::signalled("quota", Some(detail), kind, Utc::now()).unwrap(),
        );
        let mut r = req(None);
        r.agent = "agent:h/s/a".into();
        r.name = "a".into();
        r.profile = "ag".into();
        r.issue = None;
        r.worktree = Some(co.to_string_lossy().into_owned()); // live: a gone tree is refused (#779)
        s.apply(&Envelope::new(actor(), "p", Known::SpawnRequested(Box::new(r))).into_event());
        stuck(&host, &s, &[], &mut crate::stuck::Seen::default()).await;
        let handoffs = host
            .replica
            .lock()
            .unwrap()
            .all()
            .unwrap()
            .iter()
            .filter(
                |e| matches!(&e.body, Body::Known(Known::SpawnRequested(sp)) if sp.profile == "dv"),
            )
            .count();
        assert_eq!(
            handoffs, 1,
            "a far {kind} quota reset hands off immediately"
        );
    }

    #[tokio::test]
    async fn a_stall_is_reported_once_per_episode() {
        let dir = tempfile::tempdir().unwrap();
        let _co = checkout(dir.path());
        let (host, _stub) = run(dir.path(), &[]).await;
        let mut old = Envelope::new(
            host_actor(),
            "p",
            Known::MsgSent(MsgSent {
                to: "agent:h/s/lead".into(),
                kind: "STALLED".into(),
                reference: "agent:h/s/a".into(),
                text: "idle".into(),
                closes: Vec::new(),
                group: None,
            }),
        )
        .into_event();
        old.ts = Utc::now() - chrono::Duration::minutes(10);
        // Episode 1 (idle since 30m ago, classified 15m ago): folding the earlier STALLED moves the ladder to Pushed.
        let mut s = stalled_state(Some("agent:h/s/lead"));
        s.agents.get_mut("agent:h/s/a").unwrap().since = Utc::now() - chrono::Duration::minutes(30);
        s.apply(&old);
        stuck(
            &host,
            &s,
            &[old.clone()],
            &mut crate::stuck::Seen::default(),
        )
        .await;
        assert!(msgs(&host).is_empty(), "one report per episode");
        // Episode 2: the agent worked and went idle again — classified fresh, reports again.
        let mut s = stalled_state(Some("agent:h/s/lead"));
        let a = s.agents.get_mut("agent:h/s/a").unwrap();
        a.since = Utc::now() - chrono::Duration::minutes(20);
        a.worked = Some(Utc::now() - chrono::Duration::minutes(22));
        stuck(
            &host,
            &s,
            &[old.clone()],
            &mut crate::stuck::Seen::default(),
        )
        .await;
        let got = msgs(&host);
        assert_eq!(got.len(), 1, "a new episode reports again");
        let m = &got[0];
        assert_eq!(m.to, "agent:h/s/lead");
        assert_eq!(m.kind, "STALLED");
        assert_eq!(m.reference, "agent:h/s/a");
        assert!(m.text.contains("idle for 20m"), "{}", m.text);
        // Folding the replica's own msg.sent moves the ladder to Pushed, deduping the next pass.
        let events: Vec<Event> = host.replica.lock().unwrap().all().unwrap().to_vec();
        for e in &events {
            s.apply(e);
        }
        stuck(&host, &s, &events, &mut crate::stuck::Seen::default()).await;
        assert_eq!(msgs(&host).len(), 1);
    }

    #[tokio::test]
    async fn a_done_agent_deaf_to_a_rung_tell_is_stalled_once_through_its_flips() {
        // #348 x-4042 (codex): each ring flipped it `working` for a second, then `done`, so its
        // state clock restarted every few minutes and `done` was never stall-eligible. A tell
        // rung again and still unread `stall_min` after its send is the stall, whatever the flips.
        let dir = tempfile::tempdir().unwrap();
        let _co = checkout(dir.path());
        let (host, _stub) = run(dir.path(), &[]).await;
        let mut s = stalled_state(Some("agent:h/s/lead"));
        let now = Utc::now();
        let a = s.agents.get_mut("agent:h/s/a").unwrap();
        a.kind = Some("codex".into());
        a.state = AgentState::Done;
        a.since = now - chrono::Duration::minutes(1);
        a.finished = Some(now - chrono::Duration::minutes(1));
        a.worked = Some(now - chrono::Duration::minutes(1));
        s.mail.insert(
            "ask".into(),
            crate::tell::Mail::delivered(
                crate::state::Msg {
                    from: "agent:h/s/lead".into(),
                    to: "agent:h/s/a".into(),
                    kind: "ASK".into(),
                    reference: "4045".into(),
                    text: "status?".into(),
                    since: now - chrono::Duration::minutes(20),
                },
                now - chrono::Duration::minutes(1),
                3,
            ),
        );
        // A claude pane takes rings mid-turn (queued input): rings piled up while it worked
        // prove nothing until it has sat stopped `stall_min` itself.
        let min = chrono::Duration::minutes(15);
        let mut claude = s.agents["agent:h/s/a"].clone();
        claude.kind = Some("claude".into());
        assert!(crate::doctor::deaf(&s, "agent:h/s/a", &claude, now, min).is_none());
        claude.since = now - min;
        assert!(crate::doctor::deaf(&s, "agent:h/s/a", &claude, now, min).is_some());
        // Pass 1: `done` was never stall-eligible; deaf, it is classified (no push yet).
        s.episodes.clear();
        s.stalls.clear();
        stuck(&host, &s, &[], &mut crate::stuck::Seen::default()).await;
        assert!(msgs(&host).is_empty(), "first seen this pass: no push");
        let pass1 = host.replica.lock().unwrap().all().unwrap().to_vec();
        let recorded = pass1.iter().find_map(|e| match &e.body {
            Body::Known(Known::AgentStuck(st)) if st.agent == "agent:h/s/a" => Some(st.clone()),
            _ => None,
        });
        let recorded = recorded.expect("agent.stuck recorded");
        assert_eq!(recorded.cause, Some(crate::event::StuckCause::Waiting));
        assert!(recorded.detail.contains("ASK 4045"), "{}", recorded.detail);
        for e in &pass1 {
            s.apply(e);
        }
        // Pass 2: the lead is told.
        stuck(&host, &s, &[], &mut crate::stuck::Seen::default()).await;
        let got = msgs(&host);
        assert_eq!(got.len(), 1, "{got:?}");
        assert_eq!(got[0].kind, "STALLED");
        assert_eq!(got[0].to, "agent:h/s/lead");
        assert!(got[0].text.contains("ASK 4045"), "{}", got[0].text);
        let events: Vec<Event> = host.replica.lock().unwrap().all().unwrap().to_vec();
        for e in &events {
            s.apply(e);
        }
        // Another ring flips it Working -> Done: same episode, no second push.
        s.apply(
            &Envelope::new(
                host_actor(),
                "p",
                Known::AgentState(crate::event::AgentStateChanged {
                    bg_job: None,
                    agent: "agent:h/s/a".into(),
                    state: AgentState::Working,
                    session: None,
                }),
            )
            .into_event(),
        );
        s.apply(
            &Envelope::new(
                host_actor(),
                "p",
                Known::AgentState(crate::event::AgentStateChanged {
                    bg_job: None,
                    agent: "agent:h/s/a".into(),
                    state: AgentState::Done,
                    session: None,
                }),
            )
            .into_event(),
        );
        stuck(&host, &s, &events, &mut crate::stuck::Seen::default()).await;
        assert_eq!(msgs(&host).len(), 1, "one push per unread episode");
        // Read: not stalled any more (a `done` agent with nothing unread is parked).
        s.mail
            .retain(|_, m| !matches!(m.state(), crate::tell::MailState::Delivered { .. }));
        s.agents.get_mut("agent:h/s/a").unwrap().since = now - chrono::Duration::minutes(30);
        assert!(
            crate::doctor::deaf(
                &s,
                "agent:h/s/a",
                &s.agents["agent:h/s/a"],
                now,
                chrono::Duration::minutes(15)
            )
            .is_none()
        );
    }

    #[tokio::test]
    async fn a_first_classification_earns_no_push() {
        // A hold or queue record can land between the verdict and the event fold: only a
        // cause `agent.stuck` already shows — one a previous pass classified — may page.
        let dir = tempfile::tempdir().unwrap();
        let _co = checkout(dir.path());
        let (host, _stub) = run(dir.path(), &[]).await;
        let mut s = stalled_state(Some("agent:h/s/lead"));
        s.episodes.clear();
        s.stalls.clear();
        stuck(&host, &s, &[], &mut crate::stuck::Seen::default()).await;
        assert!(msgs(&host).is_empty(), "first seen this pass: no push");
        // The record folds: the next pass tells the lead once.
        for e in host.replica.lock().unwrap().all().unwrap() {
            s.apply(&e);
        }
        stuck(&host, &s, &[], &mut crate::stuck::Seen::default()).await;
        let got = msgs(&host);
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].kind, "STALLED");
    }

    #[tokio::test]
    async fn a_wait_landing_between_passes_never_pages() {
        // 15 Nov o-2927: HUNG went out 15s before its sim-queue record folded. The first
        // pass classifies but pushes nothing; the next sees the wait and stays silent.
        let dir = tempfile::tempdir().unwrap();
        let _co = checkout(dir.path());
        let (host, _stub) = run(dir.path(), &[]).await;
        let mut s = hung_state(Some("agent:h/s/lead"));
        s.episodes.clear();
        s.stalls.clear();
        stuck(&host, &s, &[], &mut crate::stuck::Seen::default()).await;
        assert!(msgs(&host).is_empty());
        // The queue record lands: the agent waits on `sim` from its worktree.
        let now = Utc::now();
        for e in host.replica.lock().unwrap().all().unwrap() {
            s.apply(&e);
        }
        s.worktrees.insert(
            crate::state::worktree_key("h", "/w/a"),
            crate::state::Worktree {
                state: crate::event::WorktreeState {
                    host: "h".into(),
                    path: "/w/a".into(),
                    repo: "/r/main".into(),
                    branch: Some("b".into()),
                    head: "abc".into(),
                    unpushed: 0,
                    dirty: 0,
                    files: vec![],
                    last_commit: now,
                    in_main: false,
                    herdr: false,
                    dirty_submodules: 0,
                },
                since: now - chrono::Duration::minutes(40),
                orphaned: None,
            },
        );
        s.agents
            .get_mut("agent:h/s/a")
            .unwrap()
            .usage
            .as_mut()
            .unwrap()
            .cwd = Some("/w/a".into());
        s.resources.insert(
            "h:sim".into(),
            crate::state::Resource {
                host: "h".into(),
                resource: "sim".into(),
                holder: Some(crate::state::Hold {
                    pid: 9,
                    started: None,
                    cwd: Some("/w/b".into()),
                    scope: Some("~5m".into()),
                    since: now,
                }),
                waiting: vec![crate::state::Hold {
                    pid: 11,
                    started: None,
                    cwd: Some("/w/a".into()),
                    scope: None,
                    since: now,
                }],
            },
        );
        stuck(&host, &s, &[], &mut crate::stuck::Seen::default()).await;
        assert!(
            msgs(&host).is_empty(),
            "a resource wait is no hang: {:?}",
            msgs(&host)
        );
    }

    #[tokio::test]
    async fn a_hung_agent_is_reported_once_per_episode() {
        let dir = tempfile::tempdir().unwrap();
        let _co = checkout(dir.path());
        let (host, _stub) = run(dir.path(), &[]).await;
        let now = Utc::now();
        // Earlier stretch: classified and pushed HUNG, then the agent turned Idle and Working
        // again — that earlier report must not dedupe the new stretch.
        let mut s = hung_state(Some("agent:h/s/lead"));
        let mut old = Envelope::new(
            host_actor(),
            "p",
            Known::MsgSent(MsgSent {
                to: "agent:h/s/lead".into(),
                kind: "HUNG".into(),
                reference: "agent:h/s/a".into(),
                text: "hung".into(),
                closes: Vec::new(),
                group: None,
            }),
        )
        .into_event();
        old.ts = now - chrono::Duration::minutes(10);
        s.apply(&old);
        assert!(matches!(
            s.stalls.get("agent:h/s/a"),
            Some(crate::stall::Ladder::Pushed { .. })
        ));
        let mut idle = Envelope::new(
            host_actor(),
            "p",
            Known::AgentState(crate::event::AgentStateChanged {
                bg_job: None,
                agent: "agent:h/s/a".into(),
                state: AgentState::Idle,
                session: None,
            }),
        )
        .into_event();
        idle.ts = now - chrono::Duration::minutes(8);
        s.apply(&idle);
        let mut working = Envelope::new(
            host_actor(),
            "p",
            Known::AgentState(crate::event::AgentStateChanged {
                bg_job: None,
                agent: "agent:h/s/a".into(),
                state: AgentState::Working,
                session: None,
            }),
        )
        .into_event();
        working.ts = now - chrono::Duration::minutes(7);
        s.apply(&working);
        // Simulate the new working stretch having lasted 40m and already classified on a prior pass.
        s.agents.get_mut("agent:h/s/a").unwrap().since = now - chrono::Duration::minutes(40);
        let mut reclassified = Envelope::new(
            host_actor(),
            "p",
            Known::AgentStuck(crate::event::AgentStuck {
                agent: "agent:h/s/a".into(),
                cause: Some(StuckCause::Unknown),
                detail: "no known cause".into(),
                until: None,
                session: None,
            }),
        )
        .into_event();
        reclassified.ts = now - chrono::Duration::minutes(5);
        s.apply(&reclassified);
        stuck(
            &host,
            &s,
            &[old.clone()],
            &mut crate::stuck::Seen::default(),
        )
        .await;
        let got = msgs(&host);
        assert_eq!(got.len(), 1);
        let m = &got[0];
        assert_eq!((m.to.as_str(), m.kind.as_str()), ("agent:h/s/lead", "HUNG"));
        assert_eq!(m.reference, "agent:h/s/a");
        assert!(m.text.contains("0% CPU"), "{}", m.text);
        // Folding the replica's own msg.sent dedupes a second pass in the same stretch.
        let events: Vec<Event> = host.replica.lock().unwrap().all().unwrap().to_vec();
        for e in &events {
            s.apply(e);
        }
        stuck(&host, &s, &events, &mut crate::stuck::Seen::default()).await;
        assert_eq!(msgs(&host).len(), 1);
    }

    /// #808: an agent whose account is out of quota on its host gets no STALLED; with the
    /// quota back, it does.
    #[tokio::test]
    async fn a_stall_of_an_agent_out_of_quota_pages_nobody() {
        let dir = tempfile::tempdir().unwrap();
        let _co = checkout(dir.path());
        let (host, _stub) = run(dir.path(), &[]).await;
        let mut s = stalled_state(Some("agent:h/s/lead"));
        let now = Utc::now();
        let quota = |exhausted: bool| crate::state::Quota {
            windows: vec![],
            plan: None,
            exhausted,
            read_at: now,
            ts: now,
            exhausted_since: exhausted.then_some(now - chrono::Duration::hours(1)),
        };
        s.quotas.insert("h:devin".into(), quota(true));
        stuck(&host, &s, &[], &mut crate::stuck::Seen::default()).await;
        assert!(
            !msgs(&host).iter().any(|m| m.kind == "STALLED"),
            "{:?}",
            msgs(&host)
        );
        s.quotas.insert("h:devin".into(), quota(false));
        stuck(&host, &s, &[], &mut crate::stuck::Seen::default()).await;
        assert!(msgs(&host).iter().any(|m| m.kind == "STALLED"));
    }

    #[tokio::test]
    async fn a_stall_goes_to_the_lead_else_the_root_else_nobody() {
        let dir = tempfile::tempdir().unwrap();
        let _co = checkout(dir.path());
        let (host, _stub) = run(dir.path(), &[]).await;
        // A declared lead is told first, even with a root coordinator up.
        let mut s = stalled_state(Some("agent:h/s/lead"));
        up_root(&mut s);
        stuck(&host, &s, &[], &mut crate::stuck::Seen::default()).await;
        let got = msgs(&host);
        assert_eq!((got.len(), got[0].to.as_str()), (1, "agent:h/s/lead"));
        // No lead: the up root-coordinator is told.
        let mut s = stalled_state(None);
        up_root(&mut s);
        stuck(&host, &s, &[], &mut crate::stuck::Seen::default()).await;
        let got = msgs(&host);
        assert_eq!((got.len(), got[1].to.as_str()), (2, "agent:h/s/root"));
        // No lead and no up root: nobody.
        let s = stalled_state(None);
        stuck(&host, &s, &[], &mut crate::stuck::Seen::default()).await;
        assert_eq!(msgs(&host).len(), 2);
        // The stalled root coordinator itself is never told — never by itself.
        let mut s = stalled_state(None);
        let r = s.agents.remove("agent:h/s/a").unwrap();
        s.roles.remove("agent:h/s/a");
        s.agents.insert("agent:h/s/root".into(), r);
        s.roles.insert(
            "agent:h/s/root".into(),
            crate::state::Role {
                level: Level::RootCoordinator,
                lead: None,
                domain: None,
                by: "agent:h/s/x".into(),
                since: Utc::now(),
            },
        );
        stuck(&host, &s, &[], &mut crate::stuck::Seen::default()).await;
        assert_eq!(msgs(&host).len(), 2);
    }

    #[tokio::test]
    async fn no_stall_msg_without_a_recipient_or_a_worked_stretch() {
        let dir = tempfile::tempdir().unwrap();
        let _co = checkout(dir.path());
        let (host, _stub) = run(dir.path(), &[]).await;
        // no role at all and no root up
        let s = stalled_state(None);
        stuck(&host, &s, &[], &mut crate::stuck::Seen::default()).await;
        // role but never worked
        let mut s = stalled_state(Some("agent:h/s/lead"));
        s.agents.get_mut("agent:h/s/a").unwrap().worked = None;
        stuck(&host, &s, &[], &mut crate::stuck::Seen::default()).await;
        // role, worked, but idle only 5m — under --stall-min
        let mut s = stalled_state(Some("agent:h/s/lead"));
        let a = s.agents.get_mut("agent:h/s/a").unwrap();
        a.since = Utc::now() - chrono::Duration::minutes(5);
        stuck(&host, &s, &[], &mut crate::stuck::Seen::default()).await;
        // an agent of another session is not this host's
        let mut s = stalled_state(Some("agent:h/s/lead"));
        let a = s.agents.remove("agent:h/s/a").unwrap();
        s.roles.remove("agent:h/s/a");
        s.agents.insert("agent:h/other/a".into(), a);
        s.roles.insert(
            "agent:h/other/a".into(),
            crate::state::Role {
                level: Level::Implementer,
                lead: Some("agent:h/s/lead".into()),
                domain: None,
                by: "agent:h/s/x".into(),
                since: Utc::now(),
            },
        );
        stuck(&host, &s, &[], &mut crate::stuck::Seen::default()).await;
        assert!(msgs(&host).is_empty());
    }

    #[test]
    fn an_unanswered_tell_escalates_one_link_up() {
        let now = Utc::now();
        let min = chrono::Duration::minutes(15);
        let mut s = State::default();
        let role = |lead: Option<&str>| crate::state::Role {
            level: Level::Implementer,
            lead: lead.map(str::to_string),
            domain: None,
            by: "agent:h/s/x".into(),
            since: now,
        };
        s.roles
            .insert("agent:h/s/a".into(), role(Some("agent:h/s/l1")));
        s.roles
            .insert("agent:h/s/l1".into(), role(Some("agent:h/s/l2")));
        // the stalled agent, idle since before the tell
        let mut up_a = Envelope::new(
            host_actor(),
            "p",
            Known::AgentUp(crate::event::AgentUp {
                agent: "agent:h/s/a".into(),
                host: "h".into(),
                kind: None,
                pane: Some("w:1".into()),
                state: AgentState::Idle,
            }),
        )
        .into_event();
        up_a.ts = now - chrono::Duration::minutes(60);
        let ses_a = up_a.id.clone();
        s.apply(&up_a);
        // l1: idle — the real ordering is send → lead working (the ring) → delivered →
        // lead idle again; the ring's own working turn is no reaction.
        s.agents.insert(
            "agent:h/s/l1".into(),
            crate::state::Agent {
                bg_job: false,
                life: String::new(),
                host: "h".into(),
                kind: None,
                pane: None,
                state: AgentState::Idle,
                since: now - chrono::Duration::minutes(15),
                worked: Some(now - min - chrono::Duration::seconds(90)),
                finished: None,
                session: String::new(),
                usage: None,
            },
        );
        s.agents.insert(
            "agent:h/s/l2".into(),
            crate::state::Agent {
                bg_job: false,
                life: String::new(),
                host: "h".into(),
                kind: None,
                pane: None,
                state: AgentState::Idle,
                since: now,
                worked: None,
                finished: None,
                session: String::new(),
                usage: None,
            },
        );
        let mut classified = Envelope::new(
            host_actor(),
            "p",
            Known::AgentStuck(crate::event::AgentStuck {
                agent: "agent:h/s/a".into(),
                cause: Some(StuckCause::Waiting),
                detail: "idle".into(),
                until: None,
                session: Some(ses_a.clone()),
            }),
        )
        .into_event();
        classified.ts = now - min - chrono::Duration::minutes(5);
        s.apply(&classified);
        let mut send = Envelope::new(
            host_actor(),
            "p",
            Known::MsgSent(MsgSent {
                to: "agent:h/s/l1".into(),
                kind: "STALLED".into(),
                reference: "agent:h/s/a".into(),
                text: "idle for 20m".into(),
                closes: Vec::new(),
                group: None,
            }),
        )
        .re(&ses_a)
        .into_event();
        send.ts = now - min - chrono::Duration::minutes(2);
        s.apply(&send);
        // Undelivered push does not escalate yet.
        assert_eq!(next_escalation(&s, "agent:h/s/a", min, now), None);
        let mut del = Envelope::new(
            host_actor(),
            "p",
            Known::MsgDelivered(MsgDelivered {
                to: "agent:h/s/l1".into(),
                observed: AgentState::Working,
                rung: None,
                attempts: Some(1),
                ack: true,
                session: None,
                taken: false,
            }),
        )
        .re(&send.id)
        .into_event();
        del.ts = now - min - chrono::Duration::minutes(1);
        let del_ts = del.ts;
        s.apply(&del);
        // l1's delivery turn predates the delivery event; nothing since — escalate to l2
        assert_eq!(
            next_escalation(&s, "agent:h/s/a", min, now),
            Some("agent:h/s/l2".to_string())
        );
        // inside the stall window, nobody is escalated to
        assert_eq!(
            next_escalation(
                &s,
                "agent:h/s/a",
                min,
                del_ts + min - chrono::Duration::seconds(1)
            ),
            None,
            "the lead still has time to react"
        );
        // a lead that worked after the delivery reacted: no escalation
        s.agents.get_mut("agent:h/s/l1").unwrap().worked = Some(now);
        assert_eq!(next_escalation(&s, "agent:h/s/a", min, now), None);
        // the next hop must be up: l2 down ends it
        let l2 = s.agents.remove("agent:h/s/l2").unwrap();
        s.agents.get_mut("agent:h/s/l1").unwrap().worked = None;
        assert_eq!(
            next_escalation(&s, "agent:h/s/a", min, now),
            None,
            "l2 is down"
        );
        // Re-insert l2 so the next check cannot pass vacuously on a missing hop.
        s.agents.insert("agent:h/s/l2".into(), l2);
        // a new episode (agent worked -> idle -> classified -> pushed) refuses a late delivery of the old push
        let mut working = Envelope::new(
            host_actor(),
            "p",
            Known::AgentState(crate::event::AgentStateChanged {
                bg_job: None,
                agent: "agent:h/s/a".into(),
                state: AgentState::Working,
                session: Some(ses_a.clone()),
            }),
        )
        .into_event();
        working.ts = now - chrono::Duration::minutes(10);
        s.apply(&working);
        let mut idle = Envelope::new(
            host_actor(),
            "p",
            Known::AgentState(crate::event::AgentStateChanged {
                bg_job: None,
                agent: "agent:h/s/a".into(),
                state: AgentState::Idle,
                session: Some(ses_a.clone()),
            }),
        )
        .into_event();
        idle.ts = now - chrono::Duration::minutes(9);
        s.apply(&idle);
        let mut classified2 = Envelope::new(
            host_actor(),
            "p",
            Known::AgentStuck(crate::event::AgentStuck {
                agent: "agent:h/s/a".into(),
                cause: Some(StuckCause::Waiting),
                detail: "idle again".into(),
                until: None,
                session: Some(ses_a.clone()),
            }),
        )
        .into_event();
        classified2.ts = now - chrono::Duration::minutes(8);
        s.apply(&classified2);
        let mut send2 = Envelope::new(
            host_actor(),
            "p",
            Known::MsgSent(MsgSent {
                to: "agent:h/s/l1".into(),
                kind: "STALLED".into(),
                reference: "agent:h/s/a".into(),
                text: "idle again".into(),
                closes: Vec::new(),
                group: None,
            }),
        )
        .re(&ses_a)
        .into_event();
        send2.ts = now - chrono::Duration::minutes(1);
        s.apply(&send2);
        assert!(matches!(
            s.stalls.get("agent:h/s/a"),
            Some(crate::stall::Ladder::Pushed {
                msg_id,
                delivered: None,
                ..
            }) if msg_id == &send2.id
        ));
        // Re-delivering the OLD push's msg_id does not mark send2 delivered or re-open escalation.
        let mut late_del = del;
        late_del.ts = now - chrono::Duration::seconds(10);
        s.apply(&late_del);
        assert_eq!(s.stalls["agent:h/s/a"].current_delivery(), None);
        assert_eq!(
            next_escalation(&s, "agent:h/s/a", min, now + min),
            None,
            "a late delivery of an older episode's push is refused"
        );
    }

    /// #832: an idle pane with a selection dialog up is a permission-kind stop, not `waiting`.
    #[tokio::test]
    async fn an_idle_pane_with_a_dialog_open_is_not_waiting() {
        let dir = tempfile::tempdir().unwrap();
        let _co = checkout(dir.path());
        let (host, _stub) = run(
            dir.path(),
            &[(
                "agent.read",
                vec![pane_read(
                    "Which?\n❯ 1. A\n  2. B\n\nEnter to select · Esc to cancel",
                )],
            )],
        )
        .await;
        let mut s = stalled_state(Some("agent:h/s/lead"));
        s.episodes.clear();
        stuck(&host, &s, &[], &mut crate::stuck::Seen::default()).await;
        let evs = host.replica.lock().unwrap().all().unwrap().to_vec();
        assert!(
            evs.iter().any(|e| matches!(&e.body,
                Body::Known(Known::AgentStuck(st))
                    if st.cause == Some(crate::event::StuckCause::Permission) && st.detail == "dialog open")),
            "{evs:?}"
        );
    }

    #[tokio::test]
    async fn a_fresh_state_is_classified_but_never_acted_on() {
        // Idle 5m < --stall-min 15: the cause lands in agent.stuck, but no keystroke and
        // no tell fire inside the grace stretch.
        let dir = tempfile::tempdir().unwrap();
        let _co = checkout(dir.path());
        let (host, stub) = run_act(
            dir.path(),
            &[("agent.read", vec![pane_read("Press Enter to send queued")])],
        )
        .await;
        let mut s = stalled_state(Some("agent:h/s/lead"));
        s.agents.get_mut("agent:h/s/a").unwrap().since = Utc::now() - chrono::Duration::minutes(5);
        s.episodes.clear();
        stuck(&host, &s, &[], &mut crate::stuck::Seen::default()).await;
        let evs = host.replica.lock().unwrap().all().unwrap().to_vec();
        assert!(
            evs.iter().any(|e| matches!(&e.body,
                Body::Known(Known::AgentStuck(st)) if st.cause == Some(crate::event::StuckCause::Waiting))),
            "the cause is still recorded — the screen's unsent read is a hint only"
        );
        assert!(
            !stub.calls().iter().any(|m| m == "agent.send_keys"),
            "no Enter inside the grace stretch: {:?}",
            stub.calls()
        );
        assert!(msgs(&host).is_empty(), "no tell inside the grace stretch");
    }

    /// #1694: an agent on an API key with nothing left moves to `on_quota`, whether Claude Code
    /// said 402 or the key's balance did; another failure of its account does not.
    #[tokio::test]
    async fn an_agent_out_of_credit_is_handed_to_on_quota() {
        let cfg = "session = \"s\"\nbrief = \"b.md\"\n[profiles.or]\nkind = \"claude\"\non_quota = \"sub\"\nenv_file = { ANTHROPIC_AUTH_TOKEN = \"~/k\" }\nprefix = \"or-\"\n[profiles.sub]\nkind = \"claude\"\n[[rules]]\nprofile = \"or\"\n";
        for (why, signal_name, detail, balance_out, moved) in [
            (
                "Claude Code's 402",
                Some("error"),
                Some("API Error: 402 Insufficient credits"),
                false,
                true,
            ),
            ("an empty balance", None, None, true, true),
            (
                "a refused key",
                Some("account"),
                Some("API Error: 401 No auth credentials found"),
                false,
                false,
            ),
            (
                "another error",
                Some("error"),
                Some("API Error: 529"),
                false,
                false,
            ),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let co = checkout(dir.path());
            std::fs::write(co.join(".agent-fleet/fleet.toml"), cfg).unwrap();
            std::fs::write(co.join(".agent-fleet/b.md"), "do it").unwrap();
            let (host, _stub) = run_act(dir.path(), &[]).await;
            let mut s = stalled_state(Some("agent:h/s/lead"));
            s.agents.get_mut("agent:h/s/a").unwrap().kind = Some("claude".into());
            if balance_out {
                s.quotas.insert(
                    "h:key@~/k".into(),
                    crate::state::Quota {
                        windows: Vec::new(),
                        plan: Some("no credit".into()),
                        exhausted: true,
                        read_at: Utc::now(),
                        ts: Utc::now(),
                        exhausted_since: Some(Utc::now() - chrono::Duration::hours(1)),
                    },
                );
            }
            let mut r = req(None);
            r.agent = "agent:h/s/a".into();
            r.name = "a".into();
            r.profile = "or".into();
            r.issue = None;
            r.worktree = Some(co.to_string_lossy().into_owned());
            s.apply(&Envelope::new(actor(), "p", Known::SpawnRequested(Box::new(r))).into_event());
            if let Some(name) = signal_name {
                signal(&mut s, "agent:h/s/a", name, detail);
            }
            stuck(&host, &s, &[], &mut crate::stuck::Seen::default()).await;
            let asked: Vec<_> = host
                .replica
                .lock()
                .unwrap()
                .all()
                .unwrap()
                .into_iter()
                .filter_map(|e| match e.body {
                    Body::Known(Known::SpawnRequested(r)) => Some(r.profile),
                    _ => None,
                })
                .collect();
            let want: &[&str] = if moved { &["sub"] } else { &[] };
            assert_eq!(asked, want, "{why}: {:?}", msgs(&host));
        }
    }

    #[tokio::test]
    async fn a_quota_handoff_never_targets_the_same_account() {
        let cfg = |to: &str, kind: &str| {
            format!(
                "session = \"s\"\nbrief = \"b.md\"\n[profiles.sonnet]\nkind = \"claude\"\non_quota = \"{to}\"\n[profiles.{to}]\nkind = \"{kind}\"\nprefix = \"{to}-\"\n[[rules]]\nprofile = \"sonnet\"\n"
            )
        };
        let scene = |dir: &Path, cfg: &str| {
            let co = checkout(dir);
            std::fs::write(co.join(".agent-fleet/fleet.toml"), cfg).unwrap();
            std::fs::write(co.join(".agent-fleet/b.md"), "do it").unwrap();
        };
        let quota_state = |dir: &Path| {
            let mut s = stalled_state(Some("agent:h/s/lead"));
            s.agents.get_mut("agent:h/s/a").unwrap().kind = Some("claude".into());
            // The spent window's far reset is what makes the quota cause a handoff.
            s.quotas.insert(
                "h:claude".into(),
                crate::state::Quota {
                    windows: vec![QuotaWindow {
                        name: "5h".into(),
                        used_pct: 100.0,
                        resets_at: Some(Utc::now() + chrono::Duration::hours(2)),
                    }],
                    plan: None,
                    exhausted: true,
                    read_at: Utc::now(),
                    ts: Utc::now(),
                    exhausted_since: Some(Utc::now() - chrono::Duration::minutes(30)),
                },
            );
            let mut r = req(None);
            r.agent = "agent:h/s/a".into();
            r.name = "a".into();
            r.profile = "sonnet".into();
            r.issue = None;
            // The handoff hands over a live tree (#779).
            r.worktree = Some(dir.join("co").to_string_lossy().into_owned());
            s.apply(&Envelope::new(actor(), "p", Known::SpawnRequested(Box::new(r))).into_event());
            s
        };
        let reqs = |host: &Host| {
            host.replica
                .lock()
                .unwrap()
                .all()
                .unwrap()
                .iter()
                .filter(|e| matches!(&e.body, Body::Known(Known::SpawnRequested(_))))
                .count()
        };
        // haiku is claude too — the same account, never a quota handoff
        let dir = tempfile::tempdir().unwrap();
        scene(dir.path(), &cfg("haiku", "claude"));
        let (host, _stub) = run_act(dir.path(), &[]).await;
        let mut s = quota_state(dir.path());
        signal(&mut s, "agent:h/s/a", "quota", None);
        stuck(&host, &s, &[], &mut crate::stuck::Seen::default()).await;
        assert_eq!(reqs(&host), 0, "no handoff onto the same account");
        let got = msgs(&host);
        assert!(
            got.iter()
                .any(|m| m.kind == "QUOTA" && m.text.contains("out of quota until")),
            "the lead is told instead: {got:?}"
        );
        // a different kind with quota free is handed to
        let dir = tempfile::tempdir().unwrap();
        scene(dir.path(), &cfg("dv", "devin"));
        let (host, _stub) = run_act(dir.path(), &[]).await;
        let mut s = quota_state(dir.path());
        signal(&mut s, "agent:h/s/a", "quota", None);
        stuck(&host, &s, &[], &mut crate::stuck::Seen::default()).await;
        assert_eq!(reqs(&host), 1, "the handoff went to the other account");
        // A target pinned elsewhere cannot take the worktree: the lead is told instead.
        let pinned = cfg("dv", "devin").replace("[profiles.dv]", "[profiles.dv]\nhost = \"other\"");
        let dir = tempfile::tempdir().unwrap();
        scene(dir.path(), &pinned);
        let (host, _stub) = run_act(dir.path(), &[]).await;
        let mut s = quota_state(dir.path());
        signal(&mut s, "agent:h/s/a", "quota", None);
        stuck(&host, &s, &[], &mut crate::stuck::Seen::default()).await;
        assert_eq!(
            reqs(&host),
            0,
            "no handoff onto a host the worktree cannot move to"
        );
        // agy as the target obeys the same login/freshness gate as a spawn: no report, no handoff.
        let dir = tempfile::tempdir().unwrap();
        scene(dir.path(), &cfg("ag", "agy"));
        let (host, _stub) = run_act(dir.path(), &[]).await;
        let mut s = quota_state(dir.path());
        signal(&mut s, "agent:h/s/a", "quota", None);
        stuck(&host, &s, &[], &mut crate::stuck::Seen::default()).await;
        assert_eq!(
            reqs(&host),
            0,
            "agy without a fresh quota report is not a target"
        );
        // With a fresh report the same target is eligible.
        let dir = tempfile::tempdir().unwrap();
        scene(dir.path(), &cfg("ag", "agy"));
        let (host, _stub) = run_act(dir.path(), &[]).await;
        let mut s = quota_state(dir.path());
        s.quotas.insert("h:agy".into(), agy_valid("h"));
        signal(&mut s, "agent:h/s/a", "quota", None);
        stuck(&host, &s, &[], &mut crate::stuck::Seen::default()).await;
        assert_eq!(reqs(&host), 1, "agy with fresh quota is a target");
    }

    #[tokio::test]
    async fn a_just_handed_agent_is_busy_in_the_same_pass() {
        // #779: with its tree gone the handoff is refused and the QUOTA tell says why.
        for gone in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let co = checkout(dir.path());
            let tree = if gone {
                dir.path().join("gone")
            } else {
                co.clone()
            };
            std::fs::write(
            co.join(".agent-fleet/fleet.toml"),
            "session = \"s\"\nbrief = \"b.md\"\n[profiles.devin]\nkind = \"devin\"\non_quota = \"sonnet\"\nprefix = \"dv-\"\n[profiles.sonnet]\nkind = \"claude\"\nprefix = \"s-\"\n[[rules]]\nprofile = \"devin\"\n",
        )
        .unwrap();
            std::fs::write(co.join(".agent-fleet/b.md"), "do it").unwrap();
            // a: up 20m, never worked, spawn answered 10m ago, devin quota out with a far
            // reset — handoffs() hands it to on_quota. It also carries a quota signal — check
            // would hand it off AGAIN without the just-handed set.
            let (host, _stub) = run_act(dir.path(), &[]).await;
            let mut s = State::default();
            s.roles.insert(
                "agent:h/s/a".into(),
                crate::state::Role {
                    level: Level::Implementer,
                    lead: Some(crate::event::COORDINATOR.into()),
                    domain: None,
                    by: "agent:h/s/x".into(),
                    since: Utc::now(),
                },
            );
            s.quotas.insert(
                "h:devin".into(),
                crate::state::Quota {
                    windows: vec![QuotaWindow {
                        name: "day".into(),
                        used_pct: 100.0,
                        resets_at: Some(Utc::now() + chrono::Duration::hours(2)),
                    }],
                    plan: None,
                    exhausted: true,
                    read_at: Utc::now(),
                    ts: Utc::now(),
                    exhausted_since: Some(Utc::now() - chrono::Duration::minutes(30)),
                },
            );
            s.agents.insert(
                "agent:h/s/a".into(),
                crate::state::Agent {
                    bg_job: false,
                    life: String::new(),
                    host: "h".into(),
                    kind: Some("devin".into()),
                    pane: None,
                    state: AgentState::Idle,
                    since: Utc::now() - chrono::Duration::minutes(20),
                    worked: None,
                    finished: None,
                    session: String::new(),
                    usage: None,
                },
            );
            let mut r = req(None);
            r.agent = "agent:h/s/a".into();
            r.name = "a".into();
            r.issue = None;
            r.worktree = Some(tree.to_string_lossy().into_owned());
            let req_ev =
                Envelope::new(actor(), "p", Known::SpawnRequested(Box::new(r))).into_event();
            let mut res_ev = Envelope::new(
                host_actor(),
                "p",
                Known::SpawnResult(SpawnResult {
                    branch: None,
                    agent: "agent:h/s/a".into(),
                    ok: true,
                    pane: Some("w:1".into()),
                    worktree: Some(tree.to_string_lossy().into_owned()),
                    error: None,
                }),
            )
            .re(&req_ev.id)
            .into_event();
            res_ev.ts = Utc::now() - chrono::Duration::minutes(10);
            let events = [req_ev, res_ev];
            for e in &events {
                s.apply(e);
                host.replica.lock().unwrap().append(e).unwrap();
            }
            signal(&mut s, "agent:h/s/a", "quota", None);
            let count = |host: &Host| {
                host.replica
                .lock()
                .unwrap()
                .all()
                .unwrap()
                .iter()
                .filter(|e| {
                    matches!(&e.body, Body::Known(Known::SpawnRequested(r)) if r.replaces.is_some())
                })
                .count()
            };
            handoffs(&host, &s, &events, &mut HashSet::new()).await;
            if gone {
                assert_eq!(count(&host), 0, "no request for a gone tree");
                let got = msgs(&host);
                assert!(
                    got.iter().any(|m| m.kind == "QUOTA"
                        && m.text.contains("its handoff to sonnet failed")
                        && m.text.contains("`--fresh`")),
                    "{got:?}"
                );
                continue;
            }
            assert_eq!(count(&host), 1);
            stuck(&host, &s, &events, &mut crate::stuck::Seen::default()).await;
            assert_eq!(count(&host), 1, "no second handoff in the same pass");
        }
    }

    #[tokio::test]
    async fn stuck_actions_wait_for_stuck_act() {
        // A rate_limit signal whose wait is already past earns a `continue` doorbell —
        // but only with --stuck-act; off, the lead gets a tell of what would be done.
        let signal_past = |s: &mut State| {
            s.episodes.insert(
                "agent:h/s/a".into(),
                crate::state::signalled(
                    "rate_limit",
                    None,
                    "claude",
                    Utc::now() - chrono::Duration::minutes(10),
                )
                .unwrap(),
            );
        };
        let dir = tempfile::tempdir().unwrap();
        let _co = checkout(dir.path());
        let (host, _stub) = run(dir.path(), &[]).await;
        let mut s = stalled_state(Some("agent:h/s/lead"));
        signal_past(&mut s);
        stuck(&host, &s, &[], &mut crate::stuck::Seen::default()).await;
        let got = msgs(&host);
        assert!(
            got.iter().any(|m| m.kind == "RATE_LIMIT"
                && m.to == "agent:h/s/lead"
                && m.text.contains("would get a `continue`")),
            "a tell says what would be done: {got:?}"
        );
        assert!(!got.iter().any(|m| m.kind == "CONTINUE"), "no act: {got:?}");
        // On: the `continue` doorbell goes to the agent itself.
        let dir = tempfile::tempdir().unwrap();
        let _co = checkout(dir.path());
        let (host, _stub) = run_act(dir.path(), &[]).await;
        let mut s = stalled_state(Some("agent:h/s/lead"));
        signal_past(&mut s);
        stuck(&host, &s, &[], &mut crate::stuck::Seen::default()).await;
        let got = msgs(&host);
        assert!(
            got.iter()
                .any(|m| m.kind == "CONTINUE" && m.to == "agent:h/s/a"),
            "with --stuck-act the continue is sent: {got:?}"
        );
        // A restart forgets the episode: the log alone keeps the `continue` once.
        let events: Vec<Event> = host.replica.lock().unwrap().all().unwrap().to_vec();
        let mut s = stalled_state(Some("agent:h/s/lead"));
        signal_past(&mut s);
        stuck(&host, &s, &events, &mut crate::stuck::Seen::default()).await;
        let got = msgs(&host);
        assert_eq!(
            got.iter()
                .filter(|m| m.kind == "CONTINUE" && m.to == "agent:h/s/a")
                .count(),
            1,
            "the continue is deduped in the log, not only in memory: {got:?}"
        );
    }

    #[tokio::test]
    async fn a_rate_limit_notice_is_sent_once_per_reset_even_after_the_agent_flaps() {
        // The agent's `since` moves with each state flap; the same notice must not ring again (#1069).
        let dir = tempfile::tempdir().unwrap();
        let _co = checkout(dir.path());
        let (host, _stub) = run_act(dir.path(), &[]).await;
        let mut s = stalled_state(Some("agent:h/s/lead"));
        let cause = cause(StuckCause::RateLimit, None);
        let act = |text: &str| Act::Tell {
            to: "agent:h/s/lead".into(),
            kind: "RATE_LIMIT".into(),
            text: text.into(),
        };
        let a = s.agents["agent:h/s/a"].clone();
        assert!(
            super::run(
                &host,
                &s,
                &[],
                "agent:h/s/a",
                &a,
                &cause,
                &act("limited until 13:01")
            )
            .await
        );
        let events: Vec<Event> = host.replica.lock().unwrap().all().unwrap().to_vec();
        s.agents.get_mut("agent:h/s/a").unwrap().since = Utc::now() + chrono::Duration::minutes(1);
        let a = s.agents["agent:h/s/a"].clone();
        for t in ["limited until 13:01", "limited until 14:30"] {
            assert!(super::run(&host, &s, &events, "agent:h/s/a", &a, &cause, &act(t)).await);
        }
        let got = msgs(&host);
        let texts: Vec<_> = got
            .iter()
            .filter(|m| m.kind == "RATE_LIMIT")
            .map(|m| m.text.as_str())
            .collect();
        assert_eq!(
            texts,
            ["limited until 13:01", "limited until 14:30"],
            "{got:?}"
        );
    }

    #[tokio::test]
    async fn a_stuck_unmanaged_pane_is_never_typed_into() {
        // a is `agent.up` only — no spawn record, no role. Even with --stuck-act, a rate
        // limit's `continue` becomes a tell about it, never a doorbell into the pane.
        let dir = tempfile::tempdir().unwrap();
        let _co = checkout(dir.path());
        let (host, _stub) = run_act(dir.path(), &[]).await;
        let mut s = stalled_state(None);
        up_root(&mut s);
        s.episodes.insert(
            "agent:h/s/a".into(),
            crate::state::signalled(
                "rate_limit",
                None,
                "claude",
                Utc::now() - chrono::Duration::minutes(10),
            )
            .unwrap(),
        );
        stuck(&host, &s, &[], &mut crate::stuck::Seen::default()).await;
        let got = msgs(&host);
        assert!(
            !got.iter().any(|m| m.to == "agent:h/s/a"),
            "no doorbell and no push to the pane: {got:?}"
        );
        assert!(
            got.iter().any(|m| m.kind == "RATE_LIMIT"
                && m.to == "agent:h/s/root"
                && m.text.contains("outside the tree")),
            "the escalation hears instead: {got:?}"
        );
    }

    #[tokio::test]
    async fn a_never_started_agent_is_told_not_handed_off() {
        let dir = tempfile::tempdir().unwrap();
        let _co = checkout(dir.path());
        let (host, _stub) = run_act(dir.path(), &[]).await;
        let mut s = stalled_state(Some("agent:h/s/lead"));
        s.agents.get_mut("agent:h/s/a").unwrap().worked = None;
        let mut r = req(None);
        r.agent = "agent:h/s/a".into();
        r.name = "a".into();
        let req_ev = Envelope::new(actor(), "p", Known::SpawnRequested(Box::new(r))).into_event();
        let mut res_ev = Envelope::new(
            host_actor(),
            "p",
            Known::SpawnResult(SpawnResult {
                branch: None,
                agent: "agent:h/s/a".into(),
                ok: true,
                pane: Some("w:1".into()),
                worktree: Some("/w/a".into()),
                error: None,
            }),
        )
        .re(&req_ev.id)
        .into_event();
        res_ev.ts = Utc::now() - chrono::Duration::minutes(10);
        let events = [req_ev, res_ev];
        for e in &events {
            s.apply(e);
        }
        let reqs = |host: &Host| {
            host.replica
                .lock()
                .unwrap()
                .all()
                .unwrap()
                .iter()
                .filter(|e| matches!(&e.body, Body::Known(Known::SpawnRequested(_))))
                .count()
        };
        handoffs(&host, &s, &events, &mut HashSet::new()).await;
        assert_eq!(reqs(&host), 0);
        let got = msgs(&host);
        assert!(
            got.iter().any(|m| m.kind == "NEVER_STARTED"
                && m.to == "agent:h/s/lead"
                && m.text.contains("never reached working")),
            "the lead is told: {got:?}"
        );
        assert!(
            got.iter()
                .any(|m| m.kind == "SPAWN-FAILED" && m.to == "agent:h/s/x"),
            "the requester is told too: {got:?}"
        );
        // folding the emitted tells into State dedupes a second pass of the same episode
        let events: Vec<Event> = host.replica.lock().unwrap().all().unwrap().to_vec();
        for e in &events {
            s.apply(e);
        }
        handoffs(&host, &s, &events, &mut HashSet::new()).await;
        assert_eq!(msgs(&host).len(), got.len());
    }

    #[tokio::test]
    async fn a_never_started_spawn_never_rings_an_outside_tree_requester() {
        let dir = tempfile::tempdir().unwrap();
        let _co = checkout(dir.path());
        let (host, _stub) = run_act(dir.path(), &[]).await;
        let mut s = stalled_state(Some("agent:h/s/lead"));
        s.agents.get_mut("agent:h/s/a").unwrap().worked = None;
        // The requester pane is `agent.up` only — no spawn record, no role: outside the tree.
        s.agents.insert(
            "agent:h/s/stray".into(),
            crate::state::Agent {
                bg_job: false,
                life: String::new(),
                host: "h".into(),
                kind: None,
                pane: None,
                state: AgentState::Idle,
                since: Utc::now(),
                worked: None,
                finished: None,
                session: String::new(),
                usage: None,
            },
        );
        let stray = || Actor {
            kind: ActorKind::Agent,
            id: "agent:h/s/stray".into(),
        };
        let mut r = req(None);
        r.agent = "agent:h/s/a".into();
        r.name = "a".into();
        let req_ev = Envelope::new(stray(), "p", Known::SpawnRequested(Box::new(r))).into_event();
        let mut res_ev = Envelope::new(
            host_actor(),
            "p",
            Known::SpawnResult(SpawnResult {
                branch: None,
                agent: "agent:h/s/a".into(),
                ok: true,
                pane: Some("w:1".into()),
                worktree: Some("/w/a".into()),
                error: None,
            }),
        )
        .re(&req_ev.id)
        .into_event();
        res_ev.ts = Utc::now() - chrono::Duration::minutes(10);
        let events = [req_ev, res_ev];
        for e in &events {
            s.apply(e);
        }
        handoffs(&host, &s, &events, &mut HashSet::new()).await;
        let got = msgs(&host);
        assert!(
            got.iter().all(|m| m.to != "agent:h/s/stray"),
            "the pane is never rung on the fleet's own initiative: {got:?}"
        );
        assert!(
            got.iter()
                .any(|m| m.kind == "SPAWN-FAILED" && m.to == "coordinator"),
            "the coordinator hears instead: {got:?}"
        );
    }

    #[tokio::test]
    async fn a_never_started_agent_with_no_lead_still_rings_its_requester() {
        let dir = tempfile::tempdir().unwrap();
        let _co = checkout(dir.path());
        let (host, _stub) = run_act(dir.path(), &[]).await;
        let mut s = stalled_state(None);
        s.agents.get_mut("agent:h/s/a").unwrap().worked = None;
        let mut r = req(None);
        r.agent = "agent:h/s/a".into();
        r.name = "a".into();
        let req_ev = Envelope::new(actor(), "p", Known::SpawnRequested(Box::new(r))).into_event();
        let mut res_ev = Envelope::new(
            host_actor(),
            "p",
            Known::SpawnResult(SpawnResult {
                branch: None,
                agent: "agent:h/s/a".into(),
                ok: true,
                pane: Some("w:1".into()),
                worktree: Some("/w/a".into()),
                error: None,
            }),
        )
        .re(&req_ev.id)
        .into_event();
        res_ev.ts = Utc::now() - chrono::Duration::minutes(10);
        let events = [req_ev, res_ev];
        for e in &events {
            s.apply(e);
        }
        let reqs = |host: &Host| {
            host.replica
                .lock()
                .unwrap()
                .all()
                .unwrap()
                .iter()
                .filter(|e| matches!(&e.body, Body::Known(Known::SpawnRequested(_))))
                .count()
        };
        handoffs(&host, &s, &events, &mut HashSet::new()).await;
        assert_eq!(reqs(&host), 0);
        let got = msgs(&host);
        assert!(
            got.iter()
                .any(|m| m.kind == "SPAWN-FAILED" && m.to == "agent:h/s/x"),
            "the requester is told too: {got:?}"
        );
        // folding the emitted tells into State dedupes a second pass of the same episode
        let events: Vec<Event> = host.replica.lock().unwrap().all().unwrap().to_vec();
        for e in &events {
            s.apply(e);
        }
        handoffs(&host, &s, &events, &mut HashSet::new()).await;
        assert_eq!(msgs(&host).len(), got.len());
    }

    #[tokio::test]
    async fn a_never_started_quota_handoff_waits_for_stuck_act() {
        // Same setup as the same-pass handoff test, but the host runs without
        // --stuck-act: the quota handoff becomes a would-be tell, log-deduped.
        let dir = tempfile::tempdir().unwrap();
        let co = checkout(dir.path());
        std::fs::write(
            co.join(".agent-fleet/fleet.toml"),
            "session = \"s\"\nbrief = \"b.md\"\n[profiles.devin]\nkind = \"devin\"\non_quota = \"sonnet\"\nprefix = \"dv-\"\n[profiles.sonnet]\nkind = \"claude\"\nprefix = \"s-\"\n[[rules]]\nprofile = \"devin\"\n",
        )
        .unwrap();
        std::fs::write(co.join(".agent-fleet/b.md"), "do it").unwrap();
        let (host, _stub) = run(dir.path(), &[]).await;
        let mut s = State::default();
        s.quotas.insert(
            "h:devin".into(),
            crate::state::Quota {
                windows: vec![QuotaWindow {
                    name: "day".into(),
                    used_pct: 100.0,
                    resets_at: Some(Utc::now() + chrono::Duration::hours(2)),
                }],
                plan: None,
                exhausted: true,
                read_at: Utc::now(),
                ts: Utc::now(),
                exhausted_since: Some(Utc::now() - chrono::Duration::minutes(30)),
            },
        );
        s.agents.insert(
            "agent:h/s/a".into(),
            crate::state::Agent {
                bg_job: false,
                life: String::new(),
                host: "h".into(),
                kind: Some("devin".into()),
                pane: None,
                state: AgentState::Idle,
                since: Utc::now() - chrono::Duration::minutes(20),
                worked: None,
                finished: None,
                session: String::new(),
                usage: None,
            },
        );
        let mut r = req(None);
        r.agent = "agent:h/s/a".into();
        r.name = "a".into();
        r.issue = None;
        r.worktree = Some("/w/a".into());
        let req_ev = Envelope::new(actor(), "p", Known::SpawnRequested(Box::new(r))).into_event();
        let mut res_ev = Envelope::new(
            host_actor(),
            "p",
            Known::SpawnResult(SpawnResult {
                branch: None,
                agent: "agent:h/s/a".into(),
                ok: true,
                pane: Some("w:1".into()),
                worktree: Some("/w/a".into()),
                error: None,
            }),
        )
        .re(&req_ev.id)
        .into_event();
        res_ev.ts = Utc::now() - chrono::Duration::minutes(10);
        let events = [req_ev, res_ev];
        for e in &events {
            s.apply(e);
        }
        // a role for the tell to reach, its chain ending at the root
        for (id, level, lead) in [
            ("agent:h/s/a", Level::Implementer, Some("agent:h/s/lead")),
            ("agent:h/s/lead", Level::DomainLead, Some("agent:h/s/root")),
            ("agent:h/s/root", Level::RootCoordinator, None),
        ] {
            s.roles.insert(
                id.into(),
                crate::state::Role {
                    level,
                    lead: lead.map(Into::into),
                    domain: None,
                    by: "agent:h/s/x".into(),
                    since: Utc::now(),
                },
            );
        }
        handoffs(&host, &s, &events, &mut HashSet::new()).await;
        let reqs = |host: &Host| {
            host.replica
                .lock()
                .unwrap()
                .all()
                .unwrap()
                .iter()
                .filter(|e| matches!(&e.body, Body::Known(Known::SpawnRequested(_))))
                .count()
        };
        assert_eq!(reqs(&host), 0, "no handoff without --stuck-act");
        let got = msgs(&host);
        assert!(
            got.iter().any(|m| m.kind == "QUOTA"
                && m.to == "agent:h/s/lead"
                && m.text.contains("would be handed to sonnet")
                && m.text.contains("--stuck-act")),
            "one would-be tell: {got:?}"
        );
        // folding the emitted tell into State dedupes the next pass
        let events: Vec<Event> = host.replica.lock().unwrap().all().unwrap().to_vec();
        for e in &events {
            s.apply(e);
        }
        handoffs(&host, &s, &events, &mut HashSet::new()).await;
        assert_eq!(msgs(&host).len(), got.len(), "the would-be tell is once");
    }

    #[tokio::test]
    async fn a_signal_beats_the_screen_hint() {
        // The screen shows a quota line but the program signaled an error: the recorded
        // cause is the signal's, and the screen read rides the tell as a hint only.
        let dir = tempfile::tempdir().unwrap();
        let _co = checkout(dir.path());
        let (host, _stub) = run_act(
            dir.path(),
            &[("agent.read", vec![pane_read("▲ Quota exhausted")])],
        )
        .await;
        let mut s = stalled_state(Some("agent:h/s/lead"));
        signal(&mut s, "agent:h/s/a", "error", Some("HTTP 500"));
        stuck(&host, &s, &[], &mut crate::stuck::Seen::default()).await;
        let evs = host.replica.lock().unwrap().all().unwrap().to_vec();
        assert!(
            evs.iter().any(|e| matches!(&e.body,
                Body::Known(Known::AgentStuck(st)) if st.cause == Some(crate::event::StuckCause::Error))),
            "the signal names the cause: {evs:?}"
        );
        let got = msgs(&host);
        assert!(
            got.iter().any(|m| m.kind == "ERROR"
                && m.text.contains("HTTP 500")
                && m.text.contains("screen hints")),
            "the hint rides the tell: {got:?}"
        );
        assert!(!got.iter().any(|m| m.kind == "QUOTA"), "{got:?}");
    }

    #[tokio::test]
    async fn devins_exhausted_account_is_the_quota_signal() {
        // Devin emits no hooks; an idle devin agent plus an exhausted <host>:devin quota
        // IS the structured quota signal — the screen stays a hint.
        let dir = tempfile::tempdir().unwrap();
        let _co = checkout(dir.path());
        let (host, _stub) = run_act(dir.path(), &[]).await;
        let mut s = stalled_state(Some("agent:h/s/lead"));
        s.quotas.insert(
            "h:devin".into(),
            crate::state::Quota {
                windows: vec![QuotaWindow {
                    name: "cycle".into(),
                    used_pct: 100.0,
                    resets_at: Some(Utc::now() + chrono::Duration::minutes(10)),
                }],
                plan: None,
                exhausted: true,
                read_at: Utc::now(),
                ts: Utc::now(),
                exhausted_since: Some(Utc::now() - chrono::Duration::minutes(30)),
            },
        );
        stuck(&host, &s, &[], &mut crate::stuck::Seen::default()).await;
        let evs = host.replica.lock().unwrap().all().unwrap().to_vec();
        assert!(
            evs.iter().any(|e| matches!(&e.body,
                Body::Known(Known::AgentStuck(st)) if st.cause == Some(crate::event::StuckCause::Quota))),
            "agent.quota + idle is the quota signal: {evs:?}"
        );
        // a near reset: a tell, no handoff
        let got = msgs(&host);
        assert!(
            got.iter()
                .any(|m| m.kind == "QUOTA" && m.text.contains("out of quota until")),
            "{got:?}"
        );
    }

    #[tokio::test]
    async fn context_full_tells_and_never_hands_off() {
        let dir = tempfile::tempdir().unwrap();
        let co = checkout(dir.path());
        // Even with an on_quota target configured, context_full earns only a tell.
        std::fs::write(
            co.join(".agent-fleet/fleet.toml"),
            "session = \"s\"\nbrief = \"b.md\"\n[profiles.devin]\nkind = \"devin\"\non_quota = \"sonnet\"\nfallback = \"sonnet\"\nprefix = \"dv-\"\n[profiles.sonnet]\nkind = \"claude\"\nprefix = \"s-\"\n[[rules]]\nprofile = \"devin\"\n",
        )
        .unwrap();
        let (host, stub) = run_act(dir.path(), &[]).await;
        let mut s = stalled_state(Some("agent:h/s/lead"));
        signal(
            &mut s,
            "agent:h/s/a",
            "context_full",
            Some("context 95% used"),
        );
        stuck(&host, &s, &[], &mut crate::stuck::Seen::default()).await;
        let evs = host.replica.lock().unwrap().all().unwrap().to_vec();
        assert!(
            !evs.iter()
                .any(|e| matches!(&e.body, Body::Known(Known::SpawnRequested(_)))),
            "no automatic handoff"
        );
        assert!(
            !stub.calls().iter().any(|m| m == "agent.send_keys"),
            "no keystrokes"
        );
        let got = msgs(&host);
        assert!(
            got.iter()
                .any(|m| m.kind == "CONTEXT_FULL" && m.text.contains("context nearly full")),
            "the lead is told: {got:?}"
        );
    }

    #[tokio::test]
    async fn two_agents_with_same_short_name_on_two_hosts_do_not_suppress_each_other() {
        let dir = tempfile::tempdir().unwrap();
        let _co = checkout(dir.path());
        let (host, _stub) = run_act(dir.path(), &[]).await;
        let now = Utc::now();

        // Both agent:other/s/a and agent:h/s/a share short name "a" and report to one lead.
        let mut s = stalled_state(Some("agent:h/s/lead"));
        s.agents.insert(
            "agent:other/s/a".into(),
            crate::state::Agent {
                bg_job: false,
                life: String::new(),
                host: "other".into(),
                kind: Some("devin".into()),
                pane: None,
                state: AgentState::Idle,
                since: now - chrono::Duration::minutes(25),
                worked: Some(now - chrono::Duration::minutes(40)),
                finished: None,
                session: String::new(),
                usage: None,
            },
        );
        s.stalls.insert(
            "agent:other/s/a".into(),
            crate::stall::Ladder::Classified {
                session: String::new(),
                cause: StuckCause::Waiting,
                since: now - chrono::Duration::minutes(20),
            },
        );
        // The other host already pushed STALLED for its `a` to the shared lead.
        let other_push = Envelope::new(
            Actor {
                kind: ActorKind::Host,
                id: "host:other".into(),
            },
            "p",
            Known::MsgSent(MsgSent {
                to: "agent:h/s/lead".into(),
                kind: "STALLED".into(),
                reference: "agent:other/s/a".into(),
                text: "idle for 25m".into(),
                closes: Vec::new(),
                group: None,
            }),
        )
        .into_event();
        s.apply(&other_push);

        // Host `h` still pushes STALLED for its own `agent:h/s/a`.
        stuck(&host, &s, &[other_push], &mut crate::stuck::Seen::default()).await;
        let got = msgs(&host);
        assert!(
            got.iter()
                .any(|m| m.kind == "STALLED" && m.reference == "agent:h/s/a"),
            "other host's push must not suppress this host's agent: {got:?}"
        );

        // Same isolation for never_started: other host's NEVER_STARTED does not suppress `h`'s.
        let dir2 = tempfile::tempdir().unwrap();
        let _co2 = checkout(dir2.path());
        let (host2, _stub2) = run_act(dir2.path(), &[]).await;
        let mut s2 = stalled_state(Some("agent:h/s/lead"));
        s2.agents.get_mut("agent:h/s/a").unwrap().worked = None;
        s2.agents.insert(
            "agent:other/s/a".into(),
            crate::state::Agent {
                bg_job: false,
                life: String::new(),
                host: "other".into(),
                kind: Some("devin".into()),
                pane: None,
                state: AgentState::Idle,
                since: now - chrono::Duration::minutes(20),
                worked: None,
                finished: None,
                session: String::new(),
                usage: None,
            },
        );
        let mut r = req(None);
        r.agent = "agent:h/s/a".into();
        r.name = "a".into();
        let req_ev = Envelope::new(actor(), "p", Known::SpawnRequested(Box::new(r))).into_event();
        let mut res_ev = Envelope::new(
            host_actor(),
            "p",
            Known::SpawnResult(SpawnResult {
                branch: None,
                agent: "agent:h/s/a".into(),
                ok: true,
                pane: Some("w:1".into()),
                worktree: Some("/w/a".into()),
                error: None,
            }),
        )
        .re(&req_ev.id)
        .into_event();
        res_ev.ts = now - chrono::Duration::minutes(10);
        let other_ns = Envelope::new(
            Actor {
                kind: ActorKind::Host,
                id: "host:other".into(),
            },
            "p",
            Known::MsgSent(MsgSent {
                to: "agent:h/s/lead".into(),
                kind: "NEVER_STARTED".into(),
                reference: "agent:other/s/a".into(),
                text: "a never reached working".into(),
                closes: Vec::new(),
                group: None,
            }),
        )
        .into_event();
        let evs = [req_ev, res_ev, other_ns];
        for e in &evs {
            s2.apply(e);
        }
        handoffs(&host2, &s2, &evs, &mut HashSet::new()).await;
        let got2 = msgs(&host2);
        assert!(
            got2.iter()
                .any(|m| m.kind == "NEVER_STARTED" && m.reference == "agent:h/s/a"),
            "other host's NEVER_STARTED must not suppress this host's agent: {got2:?}"
        );
    }

    #[tokio::test]
    async fn an_unwritten_stall_push_retries_until_folded_and_a_partial_never_started_retries_the_missing_tell()
     {
        let dir = tempfile::tempdir().unwrap();
        let _co = checkout(dir.path());
        let (host, _stub) = run_act(dir.path(), &[]).await;
        let mut s = stalled_state(Some("agent:h/s/lead"));
        let mut seen = crate::stuck::Seen::default();

        // Pass 1 publishes STALLED; without folding it (simulating an unwritten push),
        // Pass 2 retries instead of being trapped by a process-local set.
        stuck(&host, &s, &[], &mut seen).await;
        assert_eq!(msgs(&host).len(), 1);
        stuck(&host, &s, &[], &mut seen).await;
        assert_eq!(msgs(&host).len(), 2, "unfolded push retries on next pass");
        for e in host.replica.lock().unwrap().all().unwrap() {
            s.apply(&e);
        }
        stuck(&host, &s, &[], &mut seen).await;
        assert_eq!(msgs(&host).len(), 2, "folded push does not repeat");

        // Partial never_started: fold ONLY SPAWN-FAILED (as if NEVER_STARTED failed to publish).
        let dir2 = tempfile::tempdir().unwrap();
        let _co2 = checkout(dir2.path());
        let (host2, _stub2) = run_act(dir2.path(), &[]).await;
        let mut s2 = stalled_state(Some("agent:h/s/lead"));
        s2.agents.get_mut("agent:h/s/a").unwrap().worked = None;
        let mut r = req(None);
        r.agent = "agent:h/s/a".into();
        r.name = "a".into();
        let req_ev = Envelope::new(actor(), "p", Known::SpawnRequested(Box::new(r))).into_event();
        let mut res_ev = Envelope::new(
            host_actor(),
            "p",
            Known::SpawnResult(SpawnResult {
                branch: None,
                agent: "agent:h/s/a".into(),
                ok: true,
                pane: Some("w:1".into()),
                worktree: Some("/w/a".into()),
                error: None,
            }),
        )
        .re(&req_ev.id)
        .into_event();
        res_ev.ts = Utc::now() - chrono::Duration::minutes(10);
        let partial = Envelope::new(
            host_actor(),
            "p",
            Known::MsgSent(MsgSent {
                to: "agent:h/s/x".into(),
                kind: "SPAWN-FAILED".into(),
                reference: "agent:h/s/a".into(),
                text: "a never reached working within 5m".into(),
                closes: Vec::new(),
                group: None,
            }),
        )
        .into_event();
        let evs = [req_ev, res_ev, partial];
        for e in &evs {
            s2.apply(e);
        }
        assert!(matches!(
            s2.never_started.get("agent:h/s/a"),
            Some(crate::stall::NeverStarted::RequesterTold { .. })
        ));
        handoffs(&host2, &s2, &evs, &mut HashSet::new()).await;
        let got = msgs(&host2);
        assert_eq!(
            got.len(),
            1,
            "only the missing lead tell is retried: {got:?}"
        );
        assert_eq!(got[0].kind, "NEVER_STARTED");
        assert_eq!(got[0].to, "agent:h/s/lead");
        for e in host2.replica.lock().unwrap().all().unwrap() {
            s2.apply(&e);
        }
        assert!(matches!(
            s2.never_started.get("agent:h/s/a"),
            Some(crate::stall::NeverStarted::Reported { .. })
        ));
        handoffs(&host2, &s2, &evs, &mut HashSet::new()).await;
        assert_eq!(msgs(&host2).len(), 1, "Reported sends nothing more");
    }

    #[tokio::test]
    async fn a_reset_stall_ladder_reclassifies_even_when_episode_is_already_recorded() {
        let dir = tempfile::tempdir().unwrap();
        let _co = checkout(dir.path());
        let (host, _stub) = run(dir.path(), &[]).await;
        // `episodes` is already recorded:true (e.g. after a Blocked -> Idle transition or a
        // pre-#659 snapshot), while `stalls` is reset/floored None.
        let mut s = stalled_state(Some("agent:h/s/lead"));
        s.stalls.insert(
            "agent:h/s/a".into(),
            crate::stall::Ladder::None {
                session: String::new(),
                floor: Some(Utc::now() - chrono::Duration::minutes(1)),
            },
        );
        // Pass 1: stuck::check must republish agent.stuck so the ladder re-enters Classified.
        stuck(&host, &s, &[], &mut crate::stuck::Seen::default()).await;
        assert!(
            msgs(&host).is_empty(),
            "reclassification pass does not push"
        );
        let pass1 = host.replica.lock().unwrap().all().unwrap().to_vec();
        assert!(
            pass1.iter().any(|e| matches!(
                &e.body,
                Body::Known(Known::AgentStuck(st))
                    if st.agent == "agent:h/s/a" && st.cause == Some(StuckCause::Waiting)
            )),
            "agent.stuck must be republished when stalls is inactive: {pass1:?}"
        );
        for e in &pass1 {
            s.apply(e);
        }
        assert!(matches!(
            s.stalls.get("agent:h/s/a"),
            Some(crate::stall::Ladder::Classified { .. })
        ));
        // Pass 2: now classified, the lead is told STALLED.
        stuck(&host, &s, &[], &mut crate::stuck::Seen::default()).await;
        let got = msgs(&host);
        assert_eq!(got.len(), 1, "{got:?}");
        assert_eq!(got[0].kind, "STALLED");
        assert_eq!(got[0].reference, "agent:h/s/a");
    }

    #[tokio::test]
    async fn stuck_tell_dedupes_full_id_quota_and_does_not_suppress_across_hosts() {
        let dir = tempfile::tempdir().unwrap();
        let _co = checkout(dir.path());
        let (host, _stub) = run_act(dir.path(), &[]).await;
        let now = Utc::now();
        let mut s = stalled_state(Some("agent:h/s/lead"));
        s.quotas.insert(
            "h:devin".into(),
            crate::state::Quota {
                windows: vec![QuotaWindow {
                    name: "cycle".into(),
                    used_pct: 100.0,
                    resets_at: Some(now + chrono::Duration::minutes(10)),
                }],
                plan: None,
                exhausted: true,
                read_at: now,
                ts: now,
                exhausted_since: Some(now - chrono::Duration::minutes(30)),
            },
        );
        // Another host's QUOTA tell for its own `a` to the same lead must NOT suppress `h`'s `a`.
        let other_quota = Envelope::new(
            Actor {
                kind: ActorKind::Host,
                id: "host:other".into(),
            },
            "p",
            Known::MsgSent(MsgSent {
                to: "agent:h/s/lead".into(),
                kind: "QUOTA".into(),
                reference: "agent:other/s/a".into(),
                text: "a is out of quota".into(),
                closes: Vec::new(),
                group: None,
            }),
        )
        .into_event();
        stuck(
            &host,
            &s,
            &[other_quota],
            &mut crate::stuck::Seen::default(),
        )
        .await;
        let got = msgs(&host);
        assert_eq!(
            got.iter()
                .filter(|m| m.kind == "QUOTA" && m.reference == "agent:h/s/a")
                .count(),
            1,
            "other host's QUOTA must not suppress this host's agent: {got:?}"
        );
        // A full-id QUOTA tell already in the log (e.g. from handoffs()) IS recognized by stuck::run.
        let events: Vec<Event> = host.replica.lock().unwrap().all().unwrap().to_vec();
        stuck(&host, &s, &events, &mut crate::stuck::Seen::default()).await;
        assert_eq!(
            msgs(&host).iter().filter(|m| m.kind == "QUOTA").count(),
            1,
            "existing full-id QUOTA tell prevents duplicate"
        );
    }
}
