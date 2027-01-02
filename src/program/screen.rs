//! What an agent program's screen says to the fleet. Here is what the programs' screens share,
//! and one function per question, which asks the program's own file (`Program::screen`); an
//! unknown kind gets the answer that stands here. Pure: reading the pane is the caller's.

use chrono::{DateTime, Duration, Utc};

use super::Program;
use crate::event::AgentState;

pub(crate) use super::claude::{CLAUDE_OFFER_CAUSE, CLAUDE_TRUST_CAUSE, CLAUDE_WOULD_ASK};
pub(crate) use super::codex::{HOOK_REVIEW_CAUSE, SWITCH_PICKER_CAUSE, limit_reset};
pub(crate) use super::devin::{queued_text, reset_at};

/// How the fleet reads one program's screen.
pub(crate) struct ProgramScreen {
    /// The cause of a startup screen that holds the agent before its brief, off the screen's
    /// lines in lower case; it names who must act. Answering one is a security decision for the
    /// operator: the fleet never types into it. `None`: no such screen of it is known.
    pub blocking: Option<Blocking>,
    pub state: StateReader,
    /// Whether the composer shows: the only place a brief can land.
    pub input_box: fn(&str) -> bool,
    /// Whether the input box on an ANSI screen holds typed, unsent text; it answers `None` when
    /// it finds no box. No function: the fleet cannot read this program's box.
    pub typed: Option<fn(&str) -> Option<String>>,
    /// Whether a rule closes the input box: a status line that ticks below it is not input.
    pub box_closed: bool,
    /// `typed` cannot tell a placeholder from typed text, so it may read text in an empty box.
    pub box_hints: bool,
    pub lines: &'static Lines,
}

/// How a program's blocking screens are told: by code, or by the lines a file names.
#[derive(Clone, Copy)]
pub(crate) enum Blocking {
    Code(fn(&[String]) -> Option<&'static str>),
    Lines(&'static [BlockingLines]),
}

/// One blocking screen of a file: every one of `lines` shows on a line.
pub(crate) struct BlockingLines {
    pub cause: &'static str,
    pub lines: &'static [&'static str],
}

/// Phrase sets: one shows when a line holds every phrase of one of them. Lower case.
pub(crate) type Phrases = &'static [&'static [&'static str]];

/// The words of a file for what its program's screen says.
pub(crate) struct StatePhrases {
    /// It waits on a person, or on a limit: `Blocked`.
    pub asking: Phrases,
    pub limited: Phrases,
    pub working: Phrases,
    pub idle: Phrases,
}

/// The lines of a screen that a file's words are looked for in.
const FILE_LINES: usize = 15;

/// The last lines of `lines` that say anything, lower case already.
fn file_lines(lines: &[String]) -> Vec<&str> {
    let said = lines.iter().rev().filter(|l| !l.trim().is_empty());
    said.take(FILE_LINES).map(String::as_str).collect()
}

impl Blocking {
    fn of(self, lines: &[String]) -> Option<&'static str> {
        match self {
            Blocking::Code(told) => told(lines),
            Blocking::Lines(screens) => {
                let tail = file_lines(lines);
                let shows = |b: &&BlockingLines| {
                    b.lines
                        .iter()
                        .all(|words| tail.iter().any(|l| l.contains(words)))
                };
                screens.iter().find(shows).map(|b| b.cause)
            }
        }
    }
}

impl StatePhrases {
    /// What `screen` says; a blocked one outranks a working one, and that an idle one.
    fn read(&self, screen: &str) -> Option<AgentState> {
        let lines: Vec<String> = screen.lines().map(str::to_lowercase).collect();
        let tail = file_lines(&lines);
        let shows = |sets: Phrases| {
            sets.iter()
                .any(|set| tail.iter().any(|l| set.iter().all(|p| l.contains(p))))
        };
        if shows(self.asking) || shows(self.limited) {
            Some(AgentState::Blocked)
        } else if shows(self.working) {
            Some(AgentState::Working)
        } else {
            shows(self.idle).then_some(AgentState::Idle)
        }
    }
}

/// Whether the screen tells the program's state, and when that counts.
#[derive(Clone, Copy)]
pub(crate) enum StateReader {
    /// It does not: only a multiplexer that knows the state itself runs this program.
    Unread,
    /// It does, for a multiplexer that knows no state of its own (tmux).
    Plain(fn(&str) -> Option<AgentState>),
    /// As `Plain`, and its `Blocked`, the program's own prompt, outranks herdr's status, which
    /// does not follow all of them (#2891).
    Prompt(fn(&str) -> Option<AgentState>),
    /// It outranks herdr's status too, which does not follow the program's limit notice: Devin
    /// at a rate limit, Codex at its usage limit.
    Notice(ScreenReader),
    /// As `Notice`, and it answers only while its notice shows: it tells no other state, so a
    /// multiplexer with none of its own cannot run this program.
    LimitOnly(ScreenReader),
    /// As `Plain`, by the words of a file. Such a word rings an agent and is shown; it is no
    /// proof for closing or restarting one (`word_of_a_file`).
    Words(&'static StatePhrases),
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

/// `tz` is the host's local offset, the zone a screen's wall-clock times are in.
pub(crate) type ScreenReader = fn(&str, DateTime<Utc>, chrono::FixedOffset) -> Option<Screen>;

/// What one line of the program's own UI (`chrome_lines`) says.
pub(crate) struct Lines {
    /// The program opens its notices with an alert icon, wherever they sit.
    pub alert_icons: bool,
    /// The line is a rate-limit line; `Some(wait)` is the retry window it names.
    pub rate_limit: fn(&str) -> Option<Duration>,
    /// The line is an out-of-quota banner.
    pub out_of_quota: fn(&str) -> bool,
    /// The line says the context is nearly full.
    pub context_full: fn(&str) -> bool,
    /// The line is an error banner.
    pub error: fn(&str) -> bool,
    /// Whether the screen is one of the program's own where typed text is not for this session:
    /// its list of sessions, where a line starts another one (#2617).
    pub session_list: fn(&str) -> bool,
}

/// The lines of a program with no wording of its own on record.
pub(super) const USUAL: Lines = Lines {
    alert_icons: false,
    rate_limit: usual_rate_limit,
    out_of_quota: |l| {
        let low = l.to_lowercase();
        low.contains("usage limit") || low.contains("limit reached")
    },
    context_full: any_context_full,
    error: usual_error,
    session_list: |_| false,
};

/// The lines of an agent whose program is not known at all: any program's count.
const ANY: Lines = Lines {
    alert_icons: true,
    rate_limit: usual_rate_limit,
    out_of_quota: |l| {
        (super::devin::LINES.out_of_quota)(l)
            || l.to_lowercase().contains("quota exhausted")
            || (USUAL.out_of_quota)(l)
    },
    context_full: any_context_full,
    error: |l| (super::devin::LINES.error)(l) || usual_error(l),
    session_list: |_| false,
};

pub(super) fn usual_rate_limit(line: &str) -> Option<Duration> {
    let wait = retry_in(line);
    let low = line.to_lowercase();
    (low.contains("rate limit") || low.contains("retry after") || wait.is_some())
        .then(|| wait.unwrap_or(RL_DEFAULT))
}

fn any_context_full(line: &str) -> bool {
    [
        super::devin::LINES.context_full,
        super::claude::LINES.context_full,
        super::codex::LINES.context_full,
    ]
    .iter()
    .any(|full| full(line))
}

fn usual_error(line: &str) -> bool {
    let low = line.to_lowercase();
    low.contains("something went wrong")
        || low.contains("send a message to continue")
        || low.contains("api error")
}

impl Lines {
    /// Those of the program of `kind`; `None` is an agent whose program nobody named.
    pub fn of(kind: Option<&str>) -> &'static Lines {
        match kind {
            None => &ANY,
            Some(k) => Program::of(k).map_or(&USUAL, |p| p.screen.lines),
        }
    }
}

/// Whether a `kind` agent's `screen` is its program's list of sessions: nothing is typed there.
pub(crate) fn session_list(kind: Option<&str>, screen: &str) -> bool {
    (Lines::of(kind).session_list)(screen)
}

/// The cause of a known blocking startup screen on a `kind` agent's `screen`, if one shows.
/// Each screen is one program's: another program's pane quoting the words is never one.
pub(crate) fn blocking_screen(kind: Option<&str>, screen: &str) -> Option<&'static str> {
    let blocking = Program::of(kind?)?.screen.blocking?;
    let lines: Vec<String> = screen.lines().map(str::to_lowercase).collect();
    blocking.of(&lines)
}

/// The classifier for `kind` that outranks herdr's status, if it has one.
pub(crate) fn screen_reader(kind: &str) -> Option<ScreenReader> {
    match Program::of(kind)?.screen.state {
        StateReader::Notice(read) | StateReader::LimitOnly(read) => Some(read),
        StateReader::Plain(_)
        | StateReader::Prompt(_)
        | StateReader::Words(_)
        | StateReader::Unread => None,
    }
}

/// The reader of a `kind` whose own prompt outranks herdr's status (`StateReader::Prompt`).
pub(crate) fn prompt_reader(kind: &str) -> Option<fn(&str) -> Option<AgentState>> {
    match Program::of(kind)?.screen.state {
        StateReader::Prompt(read) => Some(read),
        _ => None,
    }
}

/// What the screen alone proves of a `kind` agent's state; `None` when it proves nothing.
pub(crate) fn state_on_screen(kind: &str, screen: &str) -> Option<AgentState> {
    match Program::of(kind)?.screen.state {
        StateReader::Unread => None,
        StateReader::Plain(read) | StateReader::Prompt(read) => read(screen),
        StateReader::Words(words) => words.read(screen),
        StateReader::Notice(read) | StateReader::LimitOnly(read) => {
            read(screen, Utc::now(), *chrono::Local::now().offset()).map(|s| s.state)
        }
    }
}

/// Whether all the fleet has of a `kind` program's screen is the words of a file.
pub(crate) fn word_of_a_file(kind: Option<&str>) -> bool {
    kind.and_then(Program::of)
        .is_some_and(|p| matches!(p.screen.state, StateReader::Words(_)))
}

/// The programs whose state the screen tells.
pub(crate) fn readable() -> impl Iterator<Item = &'static str> {
    let read = |p: &&Program| {
        !matches!(
            p.screen.state,
            StateReader::Unread | StateReader::LimitOnly(_)
        )
    };
    super::all().iter().copied().filter(read).map(|p| p.kind)
}

/// Whether the composer of a `kind` agent shows on `screen`: the only place a brief can land. It
/// may hold our text, or none of it. A screen without one (a dialog, a spinner, the agent
/// mid-work) is no place to re-send. An unknown kind answers to the usual `›`/`❯` pair.
pub(crate) fn input_box_shows(kind: &str, screen: &str) -> bool {
    Program::of(kind).map_or(prompt_glyph_shows as fn(&str) -> bool, |p| {
        p.screen.input_box
    })(screen)
}

/// `›` or `❯` opens one of the last lines.
pub(super) fn prompt_glyph_shows(screen: &str) -> bool {
    let glyph = |l: &&str| l.trim_start().starts_with(['›', '❯']);
    last_said(screen).iter().any(glyph)
}

/// The last five lines that say anything, the lowest first.
pub(super) fn last_said(screen: &str) -> Vec<&str> {
    let said = screen.lines().rev().filter(|l| !l.trim().is_empty());
    said.take(5).collect()
}

/// Whether the fleet has a reader of `kind`'s input box: without one, "nothing typed" says
/// nothing.
pub(crate) fn box_reader(kind: &str) -> bool {
    Program::of(kind).is_some_and(|p| p.screen.typed.is_some())
}

/// Whether text `kind`'s reader finds in its box was typed: not so for one that reads a
/// placeholder too.
pub(crate) fn box_tells_text(kind: &str) -> bool {
    box_reader(kind) && Program::of(kind).is_some_and(|p| !p.screen.box_hints)
}

/// Whether `kind`'s input box on `ansi` holds typed, unsent text. `None`: no box found, or a
/// program whose box the fleet cannot read. The left-over of a terminal's answers is no text;
/// who types next takes it out first (`stuck::box_to_type`).
pub(crate) fn typed(kind: &str, ansi: &str) -> Option<bool> {
    let text = Program::of(kind)?.screen.typed?(ansi)?;
    Some(!text.is_empty() && !terminal_answer(&text))
}

/// What `kind`'s input box on `ansi` holds, when that is only the left-over of a terminal's
/// answers.
pub(crate) fn stray_answer(kind: &str, ansi: &str) -> Option<String> {
    let text = Program::of(kind)?.screen.typed?(ansi)?;
    terminal_answer(&text).then_some(text)
}

/// Whether `text`, a box's with no white space, is nothing but ends of the answers a terminal
/// gives a program that asks where its cursor is (#2822): `84;3R`, `[69;3R`, `3Rc` (the `c` is
/// of the next answer), one or more. A lone letter, `3R` or a word more is a person's.
pub(crate) fn terminal_answer(text: &str) -> bool {
    let mut rest = text;
    while !rest.is_empty() {
        let Some((place, after)) = rest.split_once('R') else {
            return false;
        };
        let (row_col, more) = (
            place.strip_prefix('[').unwrap_or(place),
            after.strip_prefix('c'),
        );
        let number = |n: &str| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit());
        let is_end = match row_col.split_once(';') {
            Some((row, col)) => number(row) && number(col),
            None => number(place) && more.is_some(),
        };
        if !is_end {
            return false;
        }
        rest = more.unwrap_or(after);
    }
    !text.is_empty()
}

/// What `kind`'s input box on `ansi` holds typed and unsent, white space dropped. `None` as
/// `typed`, and for a read with no style in it: a suggestion cannot be told from typed text
/// there, so nothing is held for it.
pub(crate) fn box_text(kind: &str, ansi: &str) -> Option<String> {
    if !ansi.contains('\u{1b}') {
        return None;
    }
    Program::of(kind)?.screen.typed?(ansi)
}

/// The screen as the quiet clock compares it: through the input box's lower rule, so a status
/// line that ticks under the box is not input. A box with no rule under it (Codex's) counts all
/// of its screen.
pub(crate) fn through_box(kind: &str, ansi: &str) -> String {
    let plain = plain(ansi);
    if !Program::of(kind).is_some_and(|p| p.screen.box_closed) {
        return plain;
    }
    let lines: Vec<&str> = plain.lines().collect();
    let rule = "─".repeat(10);
    let end = lines
        .iter()
        .rposition(|l| l.trim_start().starts_with(&rule))
        .map_or(lines.len(), |i| i + 1);
    lines[..end].join("\n")
}

/// The text in the input box on `screen` (ANSI) that is neither dim nor inverse. The box
/// starts at the line `start` finds in the plain lines, its text after one of `glyphs`, and it
/// ends before the first line that `ends` it.
pub(super) fn draft(
    screen: &str,
    glyphs: &[char],
    start: impl Fn(&[String]) -> Option<usize>,
    ends: impl Fn(&str) -> bool,
) -> Option<String> {
    let lines = styled_lines(screen);
    let plain: Vec<String> = lines
        .iter()
        .map(|l| l.iter().map(|(c, _)| *c).collect())
        .collect();
    let start = start(&plain)?;
    let body = lines[start..]
        .iter()
        .zip(&plain[start..])
        .take_while(|(_, p)| !ends(p));
    let mut glyph_seen = false;
    let mut typed = String::new();
    for (line, _) in body {
        for &(c, faint) in line {
            if !glyph_seen && glyphs.contains(&c) {
                glyph_seen = true;
            } else if !faint && !c.is_whitespace() {
                typed.push(c);
            }
        }
    }
    Some(typed)
}

/// A program's own alert icons — `✱`/`▲`/`✗`/`✓`, or `[i]`/`[!]`/`[X]`/`[~]` on a
/// legacy terminal. A notice opens with one of them and then its title.
const ALERT_ICONS: [&str; 10] = ["[i]", "[!]", "[x]", "[~]", "✱", "▲", "✗", "✓", "⚠", "ℹ"];

/// `line` opens with an alert icon.
pub(crate) fn alert_icon(line: &str) -> bool {
    let t = line.trim_start();
    ALERT_ICONS
        .iter()
        .any(|i| t.get(..i.len()).is_some_and(|h| h.eq_ignore_ascii_case(i)))
}

/// The text past a leading alert icon — `▲ Quota exhausted` yields `Quota exhausted`;
/// a line with no icon is itself, trimmed.
pub(crate) fn notice_text(line: &str) -> &str {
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
    let icons = Lines::of(program).alert_icons;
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
        } else if icons && alert_icon(t) {
            // a notice keeps its shape even inside a block
        } else if block || l.starts_with(char::is_whitespace) {
            out[i] = false;
        }
    }
    out
}

/// Whether the bottom of `screen` shows a selection dialog (a permission prompt, an
/// `AskUserQuestion` menu, a plan approval): an Enter typed there would pick an option on
/// the agent's behalf. Only the last lines count, so prose higher up cannot trip it.
pub(crate) fn dialog_open(screen: &str) -> bool {
    // Only what prose cannot produce counts (#825): the program's footer at the start of a line
    // (maybe behind a box border), or its cursor on a numbered option (any one: it moves). The
    // cursor is the last `❯`/`›` line: a past prompt has the program's input line below it.
    let lines: Vec<&str> = screen.lines().collect();
    let tail: Vec<&str> = bottom(&lines, 25)
        .iter()
        .rev()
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
            // A space or the line's end closes the number: `0.1.14` in the input box is none (#3045).
            n > 0
                && rest[n..]
                    .strip_prefix(['.', ')'])
                    .is_some_and(|after| after.is_empty() || after.starts_with(char::is_whitespace))
        });
    footer || cursor || question_footer(screen)
}

/// The last `n` rows of `lines`, blank ones at the end not counted: a program may draw its
/// dialog from the top of a tall pane (#3035).
pub(super) fn bottom<T: AsRef<str>>(lines: &[T], n: usize) -> &[T] {
    let blank = |l: &&T| l.as_ref().trim_matches([' ', '│', '┃']).is_empty();
    let end = lines.len() - lines.iter().rev().take_while(blank).count();
    &lines[end.saturating_sub(n)..end]
}

/// How the footer under a question of Claude Code begins, as drawn at any width: a narrow pane
/// drops the arrows (#2459). On `Submit` or `Next` of a question with several choices the cursor
/// stands on no number, so the footer is all that shows it.
const QUESTION_FOOTERS: [&str; 5] = [
    "↑/↓ to navigate · ",
    "enter to select · ",
    "enter to submit · ",
    "enter to confirm · ",
    "space to toggle · ",
];

/// Whether `screen` ends in a whole such footer, folded over up to 4 lines. Only the end: an
/// answer that quotes one has the input box below it.
pub(crate) fn question_footer(screen: &str) -> bool {
    let last: Vec<&str> = screen
        .lines()
        .rev()
        .map(|l| l.trim_matches([' ', '│', '┃']))
        .filter(|l| !l.is_empty())
        .take(4)
        .collect();
    (1..=last.len()).any(|n| {
        let foot: Vec<&str> = last[..n].iter().rev().copied().collect();
        let foot = foot.join(" ").to_lowercase();
        foot.ends_with(" · esc to cancel") && QUESTION_FOOTERS.iter().any(|f| foot.starts_with(f))
    })
}

/// A rate-limit line without a number waits this long before the `continue`.
pub(crate) const RL_DEFAULT: Duration = Duration::minutes(5);

/// "reset(s) in ~?N", "retry after N" and friends: the wait a rate-limit line names,
/// including a compound one such as `4h2m29s`.
/// Only a line that is itself about a limit — "git reset in 3 steps" is not one.
pub(crate) fn retry_in(line: &str) -> Option<Duration> {
    let low = line.to_lowercase();
    if !(low.contains("limit") || low.contains("retry") || low.contains("quota")) {
        return None;
    }
    for needle in ["reset", "retry after"] {
        let Some(pos) = low.find(needle) else {
            continue;
        };
        let rest = low[pos + needle.len()..]
            .trim_start_matches(['s', ' '])
            .trim_start();
        let rest = if needle == "reset" {
            let Some(r) = rest.strip_prefix("in") else {
                continue;
            };
            r.trim_start().trim_start_matches('~').trim_start()
        } else {
            rest
        };
        let mut rest = rest;
        let mut total = Duration::zero();
        let mut parts = 0;
        loop {
            let digits = rest.chars().take_while(|c| c.is_ascii_digit()).count();
            if digits == 0 {
                break;
            }
            let Ok(n) = rest[..digits].parse::<i64>() else {
                break;
            };
            let after = &rest[digits..];
            let unit = after.trim_start();
            let letters = unit.chars().take_while(|c| c.is_ascii_alphabetic()).count();
            let (wait, word) = match unit.chars().next() {
                Some('s') => (Duration::seconds(n), true),
                Some('h') => (Duration::hours(n), true),
                Some('m') => (Duration::minutes(n), true),
                _ => (Duration::minutes(n), false),
            };
            total += wait;
            parts += 1;
            if !word {
                break;
            }
            let letters = letters.max(1);
            rest = unit[letters..].trim_start();
            if !rest.chars().next().is_some_and(|c| c.is_ascii_digit()) {
                break;
            }
        }
        if parts > 0 {
            return Some(total);
        }
    }
    None
}

/// Each line of an ANSI screen as its characters, `true` where one is dim or inverse: a
/// program's placeholder, suggestion or cursor, never typed text.
pub(crate) fn styled_lines(screen: &str) -> Vec<Vec<(char, bool)>> {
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::host::tests::DIALOG;

    #[test]
    fn a_read_with_no_style_holds_nothing_to_tell_by() {
        let rule = "─".repeat(12);
        let plain_read = format!("{rule}\n❯ Try the tests\n{rule}\n");
        assert_eq!(box_text("claude", &plain_read), None);
        let styled = format!("\x1b[0m{plain_read}");
        assert_eq!(box_text("claude", &styled).as_deref(), Some("Trythetests"));
    }

    /// #2822: the forms seen in a box, and what is a person's.
    #[test]
    fn only_ends_of_a_terminals_answers_are_no_text() {
        for end in [
            "8;3R",
            "84;3R",
            "[69;3R",
            "3Rc",
            "8;3Rc",
            "8;3R84;3R",
            "3Rc[9;3R",
        ] {
            assert!(terminal_answer(end), "{end}");
        }
        for text in [
            "", "R", "c", "Rc", "3R", "12c", "8;3", ";3R", "8;R", "[R", "[3Rc", "8;3RR", "8;3Rcc",
            "8;3Rx", "x8;3R", "8;3;1R", "[[8;3R", "8 ;3R",
        ] {
            assert!(!terminal_answer(text), "{text}");
        }
    }

    #[test]
    fn retry_in_reads_compound_durations() {
        assert_eq!(
            retry_in("RESOURCE_EXHAUSTED: Individual quota reached. Resets in 4h2m29s."),
            Some(Duration::hours(4) + Duration::minutes(2) + Duration::seconds(29))
        );
        assert_eq!(
            retry_in("rate limit, retry after 30s"),
            Some(Duration::seconds(30))
        );
        assert_eq!(
            retry_in("quota resets in ~45 minutes"),
            Some(Duration::minutes(45))
        );
        assert_eq!(retry_in("git reset in 3 steps"), None);
    }

    #[test]
    fn typed_reads_each_programs_box() {
        let rule = "─".repeat(40);
        let claude = |line: &str| format!("out\n{rule}\n{line}\n{rule}\n  footer\n");
        assert_eq!(typed("claude", &claude("❯ ")), Some(false));
        assert_eq!(typed("claude", &claude("❯ half a thought")), Some(true));
        assert_eq!(
            typed("codex", "› \x1b[2mAsk anything\x1b[0m\n\n  x"),
            Some(false)
        );
        assert_eq!(typed("codex", "› fix it\n\n  x"), Some(true));
        let devin = |input: &str| {
            format!("out\n{rule}\n❭ {input}\n{rule}\nSWE · bypass   Context: 1k / 2k tokens\n")
        };
        assert_eq!(typed("devin", &devin("")), Some(false));
        assert_eq!(typed("devin", &devin("also this")), Some(true));
        assert_eq!(
            typed("devin", &devin("Press Enter to send queued")),
            Some(true)
        );
        let agy = |line: &str| format!("out\n{rule}\n{line}\n{rule}\n  footer\n");
        assert_eq!(typed("agy", &agy(">")), Some(false));
        assert_eq!(typed("agy", &agy("> one more")), Some(true));
        for kind in ["claude", "codex", "devin", "agy", "other"] {
            assert_eq!(typed(kind, "no box here"), None, "{kind}");
        }
    }

    /// Codex has no rule under its prompt: a rule in its transcript cuts nothing off.
    #[test]
    fn a_rule_in_a_codex_transcript_hides_nothing_below_it() {
        let rule = "─".repeat(40);
        let screen = |below: &str| format!("{rule}\n{below}\n› \n");
        assert_ne!(
            through_box("codex", &screen("a")),
            through_box("codex", &screen("b"))
        );
        assert_eq!(
            through_box("claude", &screen("a")),
            through_box("claude", &screen("b"))
        );
    }

    #[test]
    fn typed_text_is_not_a_placeholder_suggestion_or_cursor() {
        let box_of = |line: &str| {
            format!(
                "out\r\n{r}\r\n{line}\r\n{r}\r\n  footer\r\n",
                r = "─".repeat(20)
            )
        };
        let claude = |line: &str| typed("claude", &box_of(line));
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
        assert_eq!(typed("claude", "❯ 1. Yes\n  2. No\n"), None);
        assert_eq!(
            typed("codex", "› \x1b[2mAsk anything\x1b[0m\n\n  x"),
            Some(false)
        );
        assert_eq!(typed("codex", "› fix it\n\n  x"), Some(true));
    }

    /// Screens of Claude Code 2.1.358 (#2459): a question with several choices, the cursor on
    /// each line, at 120, 60, 40 and 28 columns; one of two questions; a single choice; and, last,
    /// herdr's `agent.read` with a status line of three lines and auto mode, both hidden by it.
    const QUESTIONS: &str = include_str!("screens_questions.txt");

    #[test]
    fn dialog_open_sees_a_question_wherever_its_cursor_stands() {
        for screen in QUESTIONS.split("\n=====\n") {
            assert!(dialog_open(screen), "{screen}");
            // tmux pads a screen with empty lines.
            assert!(dialog_open(&format!("{screen}\n\n\n")), "{screen}");
        }
    }

    /// #3035: a form drawn at the top of a tall pane, blank rows below, its cursor on no number.
    #[test]
    fn dialog_open_sees_a_question_above_blank_rows() {
        for footer in [
            "Enter to select · ↑/↓ to navigate · Esc to cancel",
            "↑/↓ to navigate · Enter to confirm · Esc to cancel",
        ] {
            let form = format!(
                "Which base?\n  1. main\n  2. dev\n❯ Submit\n\n{footer}{}",
                "\n".repeat(40)
            );
            assert!(dialog_open(&form), "{footer}");
        }
    }

    #[test]
    fn dialog_open_does_not_take_a_quoted_footer() {
        let below = "\n\n────────────\n❯ \n────────────\n  ⏸ manual mode on · ? for shortcuts";
        for said in [
            "⏺ The footer is:\n  ↑/↓ to navigate · enter to confirm · esc to cancel",
            "⏺ ↑/↓ to navigate · space to toggle · esc to cancel",
            "⏺ Narrow, it reads:\n  enter to confirm · esc\n  to cancel",
            "↑/↓ moves, and the box is empty",
        ] {
            assert!(!dialog_open(&format!("{said}{below}")), "{said}");
        }
        // At the very end, but not a whole footer.
        assert!(!dialog_open("⏺ Press esc to cancel"));
        assert!(!dialog_open("↑/↓ to navigate · and more"));
    }

    /// #3045: a number is a choice only with a space or the line's end after its `.` or `)`.
    #[test]
    fn dialog_open_does_not_take_a_version_in_the_box_for_a_choice() {
        let boxed = |said: &str| {
            format!(
                "⏺ Waiting for the release.\n\n────────────\n❯\u{a0}{said}\n────────────\n  ? for shortcuts"
            )
        };
        for said in [
            "0.1.14 is cut, push PR 1 of #7",
            "2.0 is live",
            "1.5 GB",
            "1)2",
        ] {
            assert!(!dialog_open(&boxed(said)), "{said}");
        }
        for choice in [
            "❯ 1. Yes",
            "❯ 12) Yes",
            "❯ 1.",
            "❯ 2)",
            "› 1.\tYes",
            "❯ 1.\u{a0}Yes",
        ] {
            assert!(dialog_open(choice), "{choice}");
        }
        // Not told from a menu without doubt, so still held.
        assert!(dialog_open(&boxed("1. push it")));
    }

    #[test]
    fn dialog_open_sees_a_permission_menu_and_not_prose() {
        assert!(dialog_open(DIALOG));
        assert!(dialog_open("Which?\n❯ 1. A\n  2. B"));
        assert!(!dialog_open(
            "⏺ I will ask: Do you want to proceed? later\n\n────────────\n❯ \n────────────"
        ));
        // A turn that ends on its own question, indented as a message's later lines are.
        assert!(!dialog_open(
            "⏺ Done, PR #12 is up.\n\n  Do you want to merge it now, or wait for review?\n\n────────────\n❯ \n────────────\n  ? for shortcuts"
        ));
        assert!(dialog_open(
            "│ Do you want to proceed?\n│ ❯ 1. Yes\n│   2. No\n│ Esc to cancel"
        ));
        // An agent's own numbered list, then its question.
        assert!(!dialog_open(
            "⏺ Two ways on:\n\n  1. Merge now.\n  2. Wait for review.\n\n  Do you want to merge it now?\n\n────────────\n❯ \n────────────\n  ? for shortcuts"
        ));
        assert!(!dialog_open("────────────\n❯ \n────────────"));
        // A past human prompt that starts with a number, the input line below it.
        assert!(!dialog_open(
            "❯ 0.9.5 broke the ring, look\n\n⏺ Looking.\n\n────────────\n❯ \n────────────\n  ? for shortcuts"
        ));
        assert!(!dialog_open(
            "› 1. Fix the ring\n\n• Fixing.\n\n› Ask Codex to do anything\n\n  gpt medium · Ready"
        ));
        // The footer alone, its cursor's option out of the tail.
        assert!(dialog_open(&format!(
            "❯ 1. main{}\n\nEnter to select · ↑/↓ to navigate · Esc to cancel",
            "\n    preview".repeat(30)
        )));
        // Fixtures from rotate.rs (`/exit`), spawn.rs (claude's select, codex's switch picker and
        // hooks dialog).
        for screen in [
            "  Background work is running\n  ❯ 1. Exit and stop tasks\n    2. Move to background and exit\n    3. Stay\n  Enter to confirm · Esc to cancel\n",
            " Do you want to proceed?\n ❯ 1. Yes, and don't ask again\n   2. No, tell Claude what to do\n enter to confirm · esc to cancel\n",
            "\n  Approaching rate limits\n  Switch to gpt-5.4-mini for lower credit usage?\n\n› 1. Switch to gpt-5.4-mini   Uses fewer credits for upcoming turns\n  2. Keep current model\n\n  Press enter to confirm or esc to go back\n",
            "  Hooks need review\n\n  1 hook is new or changed.\n\n› 1. Review hooks\n  2. Trust all and continue\n\n  enter confirm · esc skip\n",
        ] {
            assert!(dialog_open(screen), "{screen}");
        }
        // A tall question with the cursor moved to option 2 and option 1 out of the tail: the
        // cursor alone, and the footer alone, each show it.
        let tall = format!(
            "  1. main{}\n❯ 2. dev\n  3. Type something.",
            "\n    preview".repeat(30)
        );
        assert!(dialog_open(&tall));
        assert!(dialog_open(&format!(
            "{tall}\n\nEnter to select · ↑/↓ to navigate · Esc to cancel"
        )));
        let old = format!("{DIALOG}{}", "\nfiller".repeat(40));
        assert!(!dialog_open(&old), "a dialog scrolled far up is history");
    }
}
