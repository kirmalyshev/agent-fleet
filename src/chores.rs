//! The host's housekeeping, configured per project in fleet.toml `[chores]`: nudges for a
//! stuck agent, a spawn queue that drains while a profile has a free seat, and a periodic
//! sweep command. The decisions are pure (`classify`, `Nudger::step`, `parse_queue`,
//! `pick`); `serve` runs them against herdr and the log.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration as Wait;

use chrono::{DateTime, Duration, Utc};
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::agent_id::short;
use crate::event::{
    AgentState, BlockerResolved, Envelope, Known, MsgSent, RecordState, TaskRecord, TaskState,
    TaskStateChanged,
};
use crate::fleet_config::{NudgeCfg, QueueCfg, SweepCfg, WatchCfg};
use crate::forge::Told;
use crate::host::Host;
use crate::mux::{NotTaken, herdr_call};
use crate::state::State;
pub(crate) use crate::state::{Record, record_of};
use crate::stuck::InBox;

const WATCH_LINE: usize = 300;

/// The last non-empty line of a log's tail and whether it is clean. No line is clean.
fn judge_log(tail: &str, bad: &str) -> (bool, String) {
    let line = tail
        .lines()
        .rev()
        .find(|l| !l.trim().is_empty())
        .unwrap_or("");
    (
        !line.contains(bad),
        line.trim().chars().take(WATCH_LINE).collect(),
    )
}

/// `systemctl show -p ActiveState -p Result` output: not ok while the unit is `failed`.
fn judge_unit(show: &str) -> (bool, String) {
    let ok = !show.lines().any(|l| l.trim() == "ActiveState=failed");
    let line = show.lines().map(str::trim).collect::<Vec<_>>().join(" ");
    (ok, line.chars().take(WATCH_LINE).collect())
}

/// What one watch reads now; `None` when the read itself failed (no report either way).
async fn read_watch(w: &WatchCfg) -> Option<(bool, String)> {
    if let (Some(log), Some(bad)) = (&w.log, &w.bad) {
        use std::io::{Read, Seek, SeekFrom};
        let mut f = match std::fs::File::open(crate::tmpdir::expand(log)) {
            Ok(f) => f,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                return Some((true, String::new()));
            }
            Err(e) => {
                eprintln!("agent-fleet host: watch {log}: {e}");
                return None;
            }
        };
        let len = f.metadata().ok()?.len();
        f.seek(SeekFrom::Start(len.saturating_sub(8192))).ok()?;
        let mut buf = Vec::new();
        f.read_to_end(&mut buf).ok()?;
        return Some(judge_log(&String::from_utf8_lossy(&buf), bad));
    }
    let unit = w.unit.as_ref()?;
    let mut c = tokio::process::Command::new("systemctl");
    c.args(["--user", "show", unit, "-p", "ActiveState", "-p", "Result"]);
    match crate::kill::limited(c, Wait::from_secs(5)).await {
        Ok(o) if o.status.success() => Some(judge_unit(&String::from_utf8_lossy(&o.stdout))),
        Ok(o) => {
            eprintln!(
                "agent-fleet host: watch {unit}: systemctl exited {}",
                o.status
            );
            None
        }
        Err(e) => {
            eprintln!("agent-fleet host: watch {unit}: {e:#}");
            None
        }
    }
}

// ---------- the spawn queue ----------

/// One queue line that names an issue.
#[derive(Debug, Clone, PartialEq)]
pub struct Entry {
    /// The line as written, for removing it.
    pub line: String,
    /// `owner/repo#N`.
    pub target: String,
    pub scope: Option<String>,
    /// The word as written when it was a short name (`dv-proj-12`): the agent and its branch
    /// are named by it, so two repositories' issue 12 never share a name.
    pub name: Option<String>,
}

/// `owner/repo#N` — what `agent-fleet spawn` takes.
fn is_target(w: &str) -> bool {
    let Some((repo, n)) = w.split_once('#') else {
        return false;
    };
    let Some((owner, name)) = repo.split_once('/') else {
        return false;
    };
    let ok = |s: &str| {
        !s.is_empty()
            && s.bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
    };
    ok(owner) && ok(name) && !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit())
}

/// `dv-12` as `owner/repo#12` under the longest matching alias.
fn alias_target(word: &str, aliases: &BTreeMap<String, String>) -> Option<String> {
    let (prefix, repo) = aliases
        .iter()
        .filter(|(p, _)| word.starts_with(p.as_str()))
        .max_by_key(|(p, _)| p.len())?;
    let n = &word[prefix.len()..];
    (!n.is_empty() && n.bytes().all(|b| b.is_ascii_digit())).then(|| format!("{repo}#{n}"))
}

/// The entries of a queue file, in order. Comments, blanks and other bookkeeping lines are
/// not entries.
pub fn parse_queue(text: &str, aliases: &BTreeMap<String, String>) -> Vec<Entry> {
    text.lines()
        .filter_map(|l| {
            let t = l.trim();
            if t.is_empty() || t.starts_with('#') {
                return None;
            }
            let (target, rest) = t.split_once(char::is_whitespace).unwrap_or((t, ""));
            let word = target;
            let aliased = alias_target(word, aliases);
            let name = aliased.is_some().then(|| word.to_string());
            let target = aliased.unwrap_or_else(|| word.to_string());
            is_target(&target).then(|| Entry {
                name,
                line: l.to_string(),
                target,
                scope: Some(rest.trim().to_string()).filter(|s| !s.is_empty()),
            })
        })
        .collect()
}

/// `text` without the first line equal to `line`.
pub fn drop_line(text: &str, line: &str) -> String {
    let mut gone = false;
    let mut out = String::with_capacity(text.len());
    for l in text.split_inclusive('\n') {
        if !gone && l.trim_end_matches(['\n', '\r']) == line {
            gone = true;
            continue;
        }
        out.push_str(l);
    }
    out
}

/// What a pass does with the queue: entries whose issue already has a live agent leave the
/// queue, entries with a request in flight wait, and as many of the rest as there are free
/// seats spawn.
#[derive(Debug, Default, PartialEq)]
pub struct Plan {
    pub drop: Vec<Entry>,
    pub spawn: Vec<Entry>,
}

pub fn pick(
    entries: &[Entry],
    live: &HashSet<String>,
    pending: &HashSet<String>,
    seats: usize,
) -> Plan {
    let mut plan = Plan::default();
    for e in entries {
        if live.contains(&e.target) {
            plan.drop.push(e.clone());
        } else if pending.contains(&e.target) {
            // requested, not answered: the line stays until the agent is up, so a request
            // that expires unanswered loses nothing
        } else if plan.spawn.len() < seats && !plan.spawn.iter().any(|s| s.target == e.target) {
            plan.spawn.push(e.clone());
        }
    }
    plan
}

/// The spawns that hold a seat and their issue (`State::seat_holders`).
pub fn holders(s: &State, now: DateTime<Utc>) -> Vec<&crate::state::Spawn> {
    s.seat_holders(now)
}

fn target_of(sp: &crate::state::Spawn) -> String {
    format!(
        "{}#{}",
        sp.request.repo,
        sp.request.issue.unwrap_or_default()
    )
}

/// The issues with a live agent, and those with a request in flight (`holders` less the live).
pub fn issue_sets(s: &State, now: DateTime<Utc>) -> (HashSet<String>, HashSet<String>) {
    let live: HashSet<String> = s
        .agents
        .keys()
        .filter_map(|id| s.spawn_of(id))
        .map(target_of)
        .collect();
    let pending = holders(s, now)
        .iter()
        .map(|sp| target_of(sp))
        .filter(|t| !live.contains(t))
        .collect();
    (live, pending)
}

/// The issues a request touched in the last `COOLDOWN` and that have no live agent to show for
/// it: answered (failed, or ok but the agent is gone) or past `REQUEST_MAX_AGE` with nobody
/// answering. They are not tried again yet, whatever the cause.
pub fn cooling(s: &State, now: DateTime<Utc>) -> HashSet<String> {
    s.spawns
        .values()
        .filter(|sp| match (sp.result(), sp.answered()) {
            (Some(_), Some(t)) => now - t < COOLDOWN,
            (None, _) if !s.spawn_pending(sp, now) => {
                let over = now - (sp.since + crate::state::REQUEST_MAX_AGE);
                over >= Duration::zero() && over < COOLDOWN
            }
            _ => false,
        })
        .map(target_of)
        .collect()
}

const COOLDOWN: Duration = Duration::minutes(10);

// ---------- a queue line's state ----------

/// Where a queue line stands. No slot is queued; a finished line leaves the file. Kept beside
/// the queue file (`<file>.state`, by target), so a host restart forgets nothing.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum Slot {
    /// `spawn` wrote this `spawn.requested`; only its result moves the line.
    Requested { spawn: String, at: DateTime<Utc> },
    /// The attempt failed: not tried again before `until`.
    Cooling { until: DateTime<Utc> },
}

pub type Slots = BTreeMap<String, Slot>;

/// What can happen to a line.
#[derive(Debug, Clone, Copy)]
pub enum Move<'a> {
    /// `spawn` wrote this request.
    Requested(&'a str),
    /// Nothing was requested: the issue's state is unknown or `spawn` failed.
    Failed,
    /// The `spawn.result` of request `re`.
    Answered {
        re: &'a str,
        ok: bool,
        at: DateTime<Utc>,
    },
    /// Time passed.
    Tick,
}

#[derive(Debug, PartialEq)]
pub enum Next {
    Slot(Option<Slot>),
    /// The line is done and leaves the file.
    Done,
}

/// The whole transition table; `None` refuses the move.
pub fn next(cur: Option<&Slot>, mv: &Move, now: DateTime<Utc>) -> Option<Next> {
    let cool = |from: DateTime<Utc>| {
        Next::Slot(Some(Slot::Cooling {
            until: from + COOLDOWN,
        }))
    };
    match (cur, *mv) {
        (None, Move::Requested(id)) => Some(Next::Slot(Some(Slot::Requested {
            spawn: id.to_string(),
            at: now,
        }))),
        (None, Move::Failed) => Some(cool(now)),
        (Some(Slot::Requested { spawn, .. }), Move::Answered { re, ok, at }) if spawn == re => {
            Some(if ok { Next::Done } else { cool(at) })
        }
        (Some(Slot::Requested { at, .. }), Move::Tick) => {
            let expired = *at + crate::state::REQUEST_MAX_AGE;
            (now >= expired).then(|| cool(expired))
        }
        (Some(Slot::Cooling { until }), Move::Tick) => (now >= *until).then_some(Next::Slot(None)),
        _ => None,
    }
}

/// Apply `mv` to `target`'s slot; true when the line is done.
fn step(slots: &mut Slots, target: &str, mv: Move, now: DateTime<Utc>) -> bool {
    match next(slots.get(target), &mv, now) {
        Some(Next::Slot(Some(s))) => {
            slots.insert(target.to_string(), s);
        }
        Some(Next::Slot(None)) => {
            slots.remove(target);
        }
        Some(Next::Done) => {
            slots.remove(target);
            return true;
        }
        None => {}
    }
    false
}

/// Move every slot by what the log and the clock say; the targets whose line is done.
fn settle(slots: &mut Slots, s: &State, now: DateTime<Utc>) -> Vec<String> {
    let mut done = Vec::new();
    for (target, slot) in slots.clone() {
        let answered = match &slot {
            Slot::Requested { spawn, .. } => s.spawns.get(spawn).and_then(|sp| {
                Some(Move::Answered {
                    re: spawn,
                    ok: sp.result()?.ok,
                    at: sp.answered()?,
                })
            }),
            Slot::Cooling { .. } => None,
        };
        // A request its host still runs does not expire its line.
        let running = matches!(&slot, Slot::Requested { spawn, .. }
            if s.spawns.get(spawn).is_some_and(|sp| s.spawn_pending(sp, now)));
        if answered.is_none() && running {
            continue;
        }
        if step(slots, &target, answered.unwrap_or(Move::Tick), now) {
            done.push(target);
        }
    }
    done
}

/// The request id in what `spawn` printed (`spawn.requested <id> ...`).
fn request_id(stdout: &str) -> Option<&str> {
    stdout
        .lines()
        .find_map(|l| l.strip_prefix("spawn.requested "))?
        .split_whitespace()
        .next()
}

fn slots_file(queue: &Path) -> PathBuf {
    let mut name = queue.as_os_str().to_owned();
    name.push(".state");
    name.into()
}

/// An unreadable file is no slots: the log's pending and cooling requests still hold lines.
fn load_slots(queue: &Path) -> Slots {
    let file = slots_file(queue);
    match std::fs::read(&file) {
        Ok(b) => serde_json::from_slice(&b).unwrap_or_else(|e| {
            eprintln!("agent-fleet host: queue: read {}: {e}", file.display());
            Slots::new()
        }),
        Err(e) => {
            if e.kind() != std::io::ErrorKind::NotFound {
                eprintln!("agent-fleet host: queue: read {}: {e}", file.display());
            }
            Slots::new()
        }
    }
}

fn save_slots(queue: &Path, slots: &Slots) {
    let file = slots_file(queue);
    let tmp = slots_file(&queue.with_extension("tmp"));
    let written = serde_json::to_vec(slots)
        .map_err(std::io::Error::from)
        .and_then(|b| std::fs::write(&tmp, b))
        .and_then(|_| std::fs::rename(&tmp, &file));
    if let Err(e) = written {
        eprintln!("agent-fleet host: queue: write {}: {e}", file.display());
    }
}

// ---------- nudges ----------

/// What a screen asks of the host.
#[derive(Debug, Clone, PartialEq)]
pub enum Sight {
    /// A message sits in the input box or queued behind a busy turn: `text` is what it says
    /// (empty when unreadable), `busy` when the program holds it behind a turn.
    Unsent { text: String, busy: bool },
    /// The program says it is rate limited and when it lifts.
    RateLimit(Duration),
    /// The program stopped with an error and waits for a message.
    Stopped,
}

const BUSY_HINT: &str = "Press Enter to send queued";
const STOPPED: [&str; 2] = ["Send a message to continue", "Something went wrong"];

fn tail(screen: &str, n: usize) -> Vec<&str> {
    let mut v: Vec<&str> = screen.lines().rev().take(n).collect();
    v.reverse();
    v
}

/// The minutes in a `resets in ~N` / `reset in N` on a line.
fn reset_minutes(line: &str) -> Option<i64> {
    let low = line.to_lowercase();
    let at = low.find("reset")?;
    let rest = low[at..]
        .split_once(" in")?
        .1
        .trim_start()
        .trim_start_matches('~');
    let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
    let n: i64 = digits.parse().ok()?;
    let unit = rest[digits.len()..].trim_start();
    Some(if unit.starts_with('h') {
        n * 60
    } else if unit.starts_with('d') {
        n * 1440
    } else if unit.starts_with('s') {
        1
    } else {
        n
    })
}

pub fn classify(screen: &str, hints: &[String]) -> Option<Sight> {
    let bottom = tail(screen, 6);
    let busy = bottom.iter().any(|l| l.contains(BUSY_HINT));
    let hinted = bottom.iter().any(|l| {
        hints
            .iter()
            .any(|h| !h.is_empty() && l.contains(h.as_str()))
    });
    let text = crate::program::screen::queued_text(screen).unwrap_or_default();
    if busy || hinted || !text.is_empty() {
        return Some(Sight::Unsent { text, busy });
    }
    let t = tail(screen, 14);
    if let Some(l) = t
        .iter()
        .rev()
        .find(|l| l.to_lowercase().contains("rate limit"))
    {
        return Some(Sight::RateLimit(Duration::minutes(
            reset_minutes(l)
                .or_else(|| t.iter().rev().find_map(|l| reset_minutes(l)))
                .unwrap_or(5),
        )));
    }
    t.iter()
        .any(|l| STOPPED.iter().any(|s| l.contains(s)))
        .then_some(Sight::Stopped)
}

/// What the host does for one agent this pass.
#[derive(Debug, Clone, PartialEq)]
pub enum Act {
    Enter,
    /// One escape, then the same text sent again.
    EscResend(String),
    /// Nothing safe left to type: a human must clear the prompt.
    Blocked(String),
    /// `Continue where you stopped.`
    Continue,
    /// Two escapes, then the continue: the spinner has not moved for `HUNG`.
    Unhang,
    /// The words an earlier Escape cleared, held back then: only the resend.
    Resend(String),
    /// The resend is given up: the lead is told that words may be lost.
    Lost,
}

/// Plain Enters tried against an unsent prompt before its text is re-sent once.
pub const ENTER_TRIES: u32 = 2;
const ENTER_EVERY: Duration = Duration::seconds(55);
/// Passes that try a resend an Escape left owed, before the lead hears of it.
const RESEND_TRIES: u32 = 5;
const CONTINUE_EVERY: Duration = Duration::minutes(5);
const BLOCKED_EVERY: Duration = Duration::minutes(10);
const HUNG: Duration = Duration::minutes(15);

/// What has been typed at one pane's current sight. `next_nudge` is its transition table.
#[derive(Debug, Default, Clone, PartialEq)]
enum Nudge {
    #[default]
    Clear,
    /// One unsent prompt, seen first without acting: a person may still be typing it.
    Unsent {
        text: String,
        enters: u32,
        last: Option<DateTime<Utc>>,
        blocked: Option<DateTime<Utc>>,
    },
    /// An Escape went out and the text it cleared has not: kept here alone, never logged.
    Resend {
        text: String,
        tries: u32,
        last: DateTime<Utc>,
    },
    /// Parked until `due`, then one continue and another park.
    RateLimited {
        due: DateTime<Utc>,
    },
    Stopped {
        last: DateTime<Utc>,
    },
}

/// Where `sight` moves `from` at `now`, and what to type. The caller keeps `from` when the
/// typing fails.
fn next_nudge(from: &Nudge, sight: Option<Sight>, now: DateTime<Utc>) -> (Nudge, Option<Act>) {
    // Words owed come first, whatever the screen shows now: it no longer holds them.
    if let Nudge::Resend { text, tries, last } = from {
        if now - *last < ENTER_EVERY {
            return (from.clone(), None);
        }
        if *tries >= RESEND_TRIES {
            return (Nudge::Clear, Some(Act::Lost));
        }
        let to = Nudge::Resend {
            text: text.clone(),
            tries: tries + 1,
            last: now,
        };
        return (to, Some(Act::Resend(text.clone())));
    }
    match sight {
        None => (Nudge::Clear, None),
        Some(Sight::Unsent { text, busy }) => match from {
            Nudge::Unsent {
                text: seen,
                enters,
                last,
                blocked,
            } if *seen == text => {
                if last.is_some_and(|t| now - t < ENTER_EVERY) {
                    return (from.clone(), None);
                }
                let enters = enters + 1;
                let mut blocked = *blocked;
                let act = if enters <= ENTER_TRIES {
                    Some(Act::Enter)
                // An Escape would interrupt the turn a busy queue waits behind.
                } else if enters == ENTER_TRIES + 1 && !busy && !text.is_empty() {
                    Some(Act::EscResend(text.clone()))
                } else if blocked.is_some_and(|t| now - t < BLOCKED_EVERY) {
                    None
                } else {
                    blocked = Some(now);
                    // Without its words: they may be a person's own, and a tell is logged.
                    Some(Act::Blocked(format!(
                        "a prompt is still in the input after {ENTER_TRIES} Enters"
                    )))
                };
                let to = Nudge::Unsent {
                    text,
                    enters,
                    last: Some(now),
                    blocked,
                };
                (to, act)
            }
            // First sighting of this text: its count starts here.
            _ => (
                Nudge::Unsent {
                    text,
                    enters: 0,
                    last: None,
                    blocked: None,
                },
                None,
            ),
        },
        Some(Sight::RateLimit(wait)) => {
            // The first sighting parks until the announced reset, so a still-limited screen
            // cannot defer it forever.
            let due = match from {
                Nudge::RateLimited { due } => *due,
                _ => now + wait,
            };
            if now < due {
                (Nudge::RateLimited { due }, None)
            } else {
                let due = now + CONTINUE_EVERY;
                (Nudge::RateLimited { due }, Some(Act::Continue))
            }
        }
        Some(Sight::Stopped) => match from {
            Nudge::Stopped { last } if now - *last < CONTINUE_EVERY => (from.clone(), None),
            _ => (Nudge::Stopped { last: now }, Some(Act::Continue)),
        },
    }
}

/// Where `from` moves once the words `text`, cleared by an Escape, were tried: held back they
/// are owed, sent they are done with, and unknown they are given up. True: tell the lead.
fn after_resend(from: Nudge, text: &str, step: Step, now: DateTime<Utc>) -> (Nudge, bool) {
    let owed = matches!(from, Nudge::Resend { .. });
    match step {
        Step::Unknown => (Nudge::Clear, true),
        Step::Sent if owed => (Nudge::Clear, false),
        Step::Held if !owed => {
            let to = Nudge::Resend {
                text: text.to_string(),
                tries: 0,
                last: now,
            };
            (to, false)
        }
        Step::Sent | Step::Held => (from, false),
    }
}

/// Said without the words: they may be a person's own, and a tell is logged.
const LOST: &str = "a message that stood in its box could not be sent again after an Escape; \
                    it may still stand there or be lost: look at the box first; who wrote it is \
                    not known";

/// One `BLOCKED` tell about `id` to its lead.
async fn tell_lead(host: &Host, s: &State, id: &str, text: String) {
    if let Some(to) = crate::doctor::escalate(s, id) {
        host.publish(host.presence(Known::MsgSent(MsgSent {
            to: to.to_string(),
            kind: "BLOCKED".into(),
            reference: short(id).to_string(),
            text,
            closes: Vec::new(),
            group: None,
            answer_by: None,
        })))
        .await;
    }
}

/// What may stand in the box for the line that follows an Escape: nothing, and for a program
/// with no reader whatever stood there before it.
fn after_escape<'a>(kind: &str, text: &'a str) -> Expect<'a> {
    match crate::program::screen::box_reader(kind) {
        true => Expect::Empty,
        false => Expect::Unsent(text),
    }
}

/// One agent's nudge state across passes.
#[derive(Debug, Default)]
pub struct Nudger {
    nudge: Nudge,
    /// Independent of `nudge`: a spinner can freeze over any sight.
    spin: Option<(u64, DateTime<Utc>)>,
    /// The agent is mid-turn: what its output says about limits or errors is not a stop.
    pub working: bool,
}

/// The screen with its timers and spinner glyphs taken out, hashed.
fn spinner_hash(screen: &str) -> Option<u64> {
    let t = tail(screen, 25);
    if !t.iter().any(|l| l.contains("(esc")) {
        return None;
    }
    let mut h = std::collections::hash_map::DefaultHasher::new();
    for l in t {
        let kept: String = l
            .chars()
            .filter(|c| !c.is_ascii_digit() && !('\u{2800}'..='\u{28ff}').contains(c))
            .collect();
        kept.hash(&mut h);
    }
    Some(h.finish())
}

impl Nudger {
    pub fn step(&mut self, screen: &str, hints: &[String], now: DateTime<Utc>) -> Option<Act> {
        let mut sight = classify(screen, hints);
        if self.working && matches!(sight, Some(Sight::RateLimit(_) | Sight::Stopped)) {
            sight = None;
        }
        // A spinner whose screen has not changed for HUNG is a hang, whatever else shows.
        match spinner_hash(screen) {
            None => self.spin = None,
            Some(h) => match self.spin {
                Some((old, since)) if old == h => {
                    if now - since >= HUNG {
                        self.spin = None;
                        return Some(Act::Unhang);
                    }
                }
                _ => self.spin = Some((h, now)),
            },
        }
        let (nudge, act) = next_nudge(&self.nudge, sight, now);
        self.nudge = nudge;
        act
    }
}

// ---------- the host side ----------

/// `Continue where you stopped.`
const CONTINUE: &str = "Continue where you stopped. Keep replies short.";
const UNHUNG: &str =
    "Your last step hung for 15+ minutes and was interrupted. Continue where you stopped.";

/// A pass of each part runs this often at most (the sweep has its own interval).
const EVERY: Duration = Duration::seconds(60);

/// The last (ok, line) of each watch, by (repository, name): two repositories may name a watch
/// alike (#2714).
type Watched = HashMap<(String, String), (bool, String)>;

/// Whether this watch read `now` the last time; `now` is kept for the next.
fn unchanged(m: &mut Watched, repo: &str, name: &str, now: &(bool, String)) -> bool {
    m.insert((repo.into(), name.into()), now.clone()).as_ref() == Some(now)
}

#[derive(Default)]
pub struct Seen {
    /// Keyed by agent and session: a new incarnation inherits no counts.
    nudgers: HashMap<(String, String), Nudger>,
    last: Option<DateTime<Utc>>,
    swept: HashMap<String, DateTime<Utc>>,
    warned: HashSet<String>,
    sweeping: Arc<std::sync::Mutex<HashSet<String>>>,
    /// Held by the records check while it runs: a hung `gh` must not stack passes — or hold
    /// the host's loop, which is why the pass runs detached like the sweep.
    checking: Arc<std::sync::atomic::AtomicBool>,
    /// The closed tasks the records check asked about.
    lately: Arc<Lately>,
    /// Each queue file's slots, the working copy: the file beside it only restores them after
    /// a restart, so a failed write loses no cooldown.
    slots: HashMap<PathBuf, Slots>,
    /// The last (ok, line) each watch reported: only a change is written.
    watched: Arc<std::sync::Mutex<Watched>>,
}

/// What may stand in an input box for one of a nudge's steps to type.
enum Expect<'a> {
    /// The unsent text the nudge saw; empty when it could not read it.
    Unsent(&'a str),
    /// Nothing.
    Empty,
    /// An Escape for a hung program: only what is seen there stops it, a hung one may show no
    /// box at all.
    Hung,
}

impl Expect<'_> {
    /// `seen`: what `in_box` says forbids typing; `None` when the box could not be read.
    /// `reader`: whether this program's box can be read for this question at all.
    fn met(&self, reader: bool, seen: Option<Option<InBox>>) -> bool {
        if !reader {
            // No look to go by: the step goes as before, over anything but the list of
            // sessions. A new line still waits for a read that worked.
            return !matches!(seen, Some(Some(InBox::SessionList)))
                && (!matches!(self, Expect::Empty) || seen.is_some());
        }
        match (self, seen) {
            (Expect::Hung, None) => true,
            (_, None) => false,
            (Expect::Hung | Expect::Empty, Some(None)) => true,
            (Expect::Unsent(saw), Some(None)) => saw.is_empty(),
            (Expect::Unsent(saw), Some(Some(InBox::Text(held)))) => {
                let saw: String = saw.split_whitespace().collect();
                // Devin's reader says `queued` for messages whose words it cannot show.
                held == saw || saw.is_empty() && held == "queued"
            }
            _ => false,
        }
    }
}

/// The longest one read, or one typing, holds the typing lock: there is one for the host, and a
/// dead pane must not hold up every ring.
const UNDER_LOCK: Wait = Wait::from_secs(if cfg!(test) { 1 } else { 5 });

/// How one step of a nudge ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Step {
    /// Nothing reached the pane.
    Held,
    Sent,
    /// Given up on, or failed after it was asked: it may still be typed.
    Unknown,
}

/// One step of a nudge: under the typing lock, one last look at the box and then `method`.
async fn typed_step(
    host: &Host,
    pane: &str,
    kind: &str,
    expect: Expect<'_>,
    method: &str,
    mut params: serde_json::Value,
) -> Step {
    let Some(_typing) = host.typing_lock().await else {
        return Step::Held;
    };
    if host.restart_holds(pane) || host.being_briefed(pane) {
        return Step::Held;
    }
    let look = crate::stuck::in_box(&host.cfg.mux, pane, kind);
    let seen = tokio::time::timeout(UNDER_LOCK, look).await;
    let reader = match expect {
        Expect::Hung => crate::program::screen::box_tells_text(kind),
        _ => crate::program::screen::box_reader(kind),
    };
    if !expect.met(reader, seen.ok().and_then(Result::ok)) {
        return Step::Held;
    }
    params["target"] = json!(pane);
    let call = herdr_call(&host.cfg.mux, method, params);
    match tokio::time::timeout(UNDER_LOCK, call).await {
        Ok(Ok(_)) => Step::Sent,
        // Certainly not acted on: never sent, or refused.
        Ok(Err(e)) if e.is::<NotTaken>() => Step::Held,
        _ => Step::Unknown,
    }
}

async fn keys(host: &Host, pane: &str, kind: &str, expect: Expect<'_>, ks: &[&str]) -> Step {
    let params = json!({ "keys": ks });
    typed_step(host, pane, kind, expect, "agent.send_keys", params).await
}

async fn prompt(host: &Host, pane: &str, kind: &str, expect: Expect<'_>, text: &str) -> Step {
    crate::typed::note(&host.cfg.data_dir, text);
    let params = json!({ "text": text });
    typed_step(host, pane, kind, expect, "agent.prompt", params).await
}

/// Whether `id` waits for something the fleet can see: an open blocker or dependency, a
/// resource held or queued for in its tree, a kept process, or a background shell.
fn waits(s: &State, id: &str, a: &crate::state::Agent, screen: &str, now: DateTime<Utc>) -> bool {
    use crate::recommend::Keep;
    crate::doctor::held(s, id, now).is_some()
        || crate::stuck::background_shell(screen)
        || crate::recommend::keeps(s, id, a, now)
            .iter()
            .any(|k| matches!(k, Keep::Resource(_) | Keep::KeptProcess | Keep::BgJob))
}

pub(crate) async fn nudge(
    host: &Arc<Host>,
    s: &State,
    repo: &str,
    cfg: &NudgeCfg,
    seen: &mut Seen,
    now: DateTime<Utc>,
) {
    let prefix = crate::agent_id::agent_prefix(&host.cfg.host, &host.cfg.session);
    seen.nudgers
        .retain(|(id, session), _| s.agents.get(id).is_some_and(|a| a.session == *session));
    for (id, a) in &s.agents {
        if !id.starts_with(&prefix)
            || s.spawn_of(id).is_none_or(|sp| sp.request.repo != repo)
            || !a
                .kind
                .as_deref()
                .is_some_and(|k| cfg.kinds.iter().any(|c| c == k))
            || !matches!(
                a.state,
                AgentState::Working | AgentState::Idle | AgentState::Blocked
            )
        {
            continue;
        }
        let Some(pane) = host.pane_of(id).filter(|p| !host.restart_holds(p)) else {
            continue;
        };
        let Some(screen) = crate::stuck::screen_of(host, &pane).await else {
            continue;
        };
        // A selection dialog takes an Enter as an answer, and a list of sessions takes a line as
        // a new one (#2617): never type into either.
        if crate::program::screen::dialog_open(&screen)
            || crate::program::screen::session_list(a.kind.as_deref(), &screen)
        {
            continue;
        }
        let n = seen
            .nudgers
            .entry((id.clone(), a.session.clone()))
            .or_default();
        n.working = a.state == AgentState::Working;
        let (before, spin) = (n.nudge.clone(), n.spin);
        let Some(act) = n.step(&screen, &cfg.unsent_hints, now) else {
            continue;
        };
        // An unmoving spinner over a wait is no hang: interrupt nothing (#1225).
        if act == Act::Unhang && waits(s, id, a, &screen, now) {
            continue;
        }
        let name = short(id);
        let p = pane.as_str();
        let kind = a.kind.as_deref().unwrap_or_default();
        // Whether anything went, or may have gone, into the pane: from then on it is a try.
        let mut pressed = false;
        let mut went = |step: Step| {
            pressed |= step != Step::Held;
            step == Step::Sent
        };
        // The words an Escape cleared, and how their resend ended.
        let mut cleared = None;
        let ok = match &act {
            Act::Enter => {
                let saw = match &n.nudge {
                    Nudge::Unsent { text, .. } => text.as_str(),
                    _ => "",
                };
                went(keys(host, p, kind, Expect::Unsent(saw), &["enter"]).await)
            }
            Act::EscResend(t) => {
                let escape = keys(host, p, kind, Expect::Unsent(t), &["escape"]).await;
                let escaped = went(escape);
                let mut resend = Step::Held;
                if escaped {
                    tokio::time::sleep(Wait::from_secs(1)).await;
                    resend = prompt(host, p, kind, after_escape(kind, t), t).await;
                }
                if escape != Step::Held {
                    cleared = Some((t, resend));
                }
                escaped && went(resend)
            }
            Act::Resend(t) => {
                let resend = prompt(host, p, kind, after_escape(kind, t), t).await;
                cleared = Some((t, resend));
                went(resend)
            }
            Act::Continue => went(prompt(host, p, kind, Expect::Empty, CONTINUE).await),
            Act::Unhang => {
                went(keys(host, p, kind, Expect::Hung, &["escape"]).await) && {
                    tokio::time::sleep(Wait::from_millis(400)).await;
                    went(keys(host, p, kind, Expect::Hung, &["escape"]).await) && {
                        tokio::time::sleep(Wait::from_secs(3)).await;
                        went(prompt(host, p, kind, Expect::Empty, UNHUNG).await)
                    }
                }
            }
            Act::Blocked(why) => {
                let text = format!("{name}: {why}; nothing sent. Clear it by hand.");
                tell_lead(host, s, id, text).await;
                true
            }
            Act::Lost => {
                tell_lead(host, s, id, format!("{name}: {LOST}")).await;
                true
            }
        };
        // Nothing was typed: the step was not tried, and the next pass takes it again. After a
        // key it counts, or a box that keeps its text through Escape would never reach a lead.
        // A resend held back counts too: its tries are bounded.
        if !ok && !pressed && !matches!(act, Act::Resend(_)) {
            n.nudge = before;
            if act == Act::Unhang {
                n.spin = spin;
            }
        }
        if let Some((text, resend)) = cleared {
            let (to, lost) = after_resend(std::mem::take(&mut n.nudge), text, resend, now);
            n.nudge = to;
            if lost {
                tell_lead(host, s, id, format!("{name}: {LOST}")).await;
            }
        }
        // A resend's words may be a person's own: not for the log.
        let step = match &act {
            Act::EscResend(_) => "EscResend".to_string(),
            Act::Resend(_) => "Resend".to_string(),
            other => format!("{other:?}"),
        };
        eprintln!(
            "agent-fleet host: nudge {name}: {step}{}",
            if ok { "" } else { " FAILED" }
        );
    }
}

/// Spawn what the queue's free seats allow, by running this binary's own `spawn` in the
/// project checkout, so the queue goes through the same routing, caps and brief as a person.
/// Whether the entry's issue is closed, asked of its forge (`AGENT_FLEET_GH` names `gh`).
async fn issue_closed(e: &Entry, gh: &str) -> Option<bool> {
    let (repo, n) = e.target.split_once('#')?;
    crate::forge::issue_closed(gh, repo, n).await
}

/// The arguments of the `agent-fleet spawn` that takes one queue entry.
fn spawn_args(e: &Entry, cfg: &QueueCfg) -> Vec<String> {
    // The queue has its own retry and cooldown: a refusal for the limits stays its own.
    let mut a: Vec<String> = ["spawn", &e.target, "--no-wait", "--no-queue"]
        .map(String::from)
        .into();
    if let Some(sc) = &e.scope {
        a.extend(["--scope".into(), sc.clone()]);
    }
    if let Some(n) = &e.name {
        a.extend(["--name".into(), n.clone(), "--branch".into(), n.clone()]);
    }
    if let Some(w) = &cfg.write_as {
        a.extend(["--as".into(), w.clone()]);
    }
    a
}

/// The programs a queue pass runs: this binary's `spawn`, and `gh`.
struct Bins {
    exe: PathBuf,
    gh: String,
}

async fn queue(
    s: &State,
    cfg: &QueueCfg,
    seats: usize,
    checkout: &Path,
    seen: &mut Seen,
    bins: &Bins,
    now: DateTime<Utc>,
) {
    let file = crate::tmpdir::expand(&cfg.file);
    let text = match std::fs::read_to_string(&file) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return,
        Err(e) => {
            eprintln!("agent-fleet host: queue: read {}: {e}", file.display());
            return;
        }
    };
    let (live, pending) = issue_sets(s, now);
    let cold = cooling(s, now);
    // An entry in flight or cooling holds its line but not a seat: the next one goes first.
    // Its entries name issues, which a repository that is not on GitHub does not have.
    let mut entries = parse_queue(&text, &cfg.aliases);
    entries.retain(|e| {
        let repo = e.target.split_once('#').map_or("", |(r, _)| r);
        crate::forge::to_ask(repo) == crate::forge::Forge::GitHub
    });
    let slots = seen
        .slots
        .entry(file.clone())
        .or_insert_with(|| load_slots(&file));
    let before = slots.clone();
    // A slot whose line a person removed is forgotten: the line added again is queued.
    slots.retain(|t, _| entries.iter().any(|e| &e.target == t));
    let mut handled: Vec<String> = Vec::new();
    for target in settle(slots, s, now) {
        eprintln!("agent-fleet host: queue: dropped {target} (spawned)");
        handled.extend(
            entries
                .iter()
                .find(|e| e.target == target)
                .map(|e| e.line.clone()),
        );
    }
    let mut hold = pending;
    hold.extend(cold);
    hold.extend(slots.keys().cloned());
    let open: Vec<Entry> = entries
        .into_iter()
        .filter(|e| !handled.contains(&e.line))
        .collect();
    let plan = pick(&open, &live, &hold, seats);
    for e in &plan.drop {
        slots.remove(&e.target);
        handled.push(e.line.clone());
        eprintln!(
            "agent-fleet host: queue: dropped {} (already live)",
            e.target
        );
    }
    for e in &plan.spawn {
        // A line for a closed issue is stale work: it leaves the queue unspawned. An answer
        // that cannot be had holds the line for the next pass.
        match issue_closed(e, &bins.gh).await {
            Some(true) => {
                handled.push(e.line.clone());
                eprintln!(
                    "agent-fleet host: queue: dropped {} (issue closed)",
                    e.target
                );
                continue;
            }
            Some(false) => {}
            None => {
                // cool it like a failed spawn: the next line gets the seat
                step(slots, &e.target, Move::Failed, now);
                eprintln!(
                    "agent-fleet host: queue: {} state unknown, retry in 10m",
                    e.target
                );
                continue;
            }
        }
        let mut c = tokio::process::Command::new(&bins.exe);
        c.args(spawn_args(e, cfg));
        c.current_dir(checkout);
        match crate::kill::limited(c, Wait::from_secs(60)).await {
            Ok(o) if o.status.success() => {
                // The line stays: it leaves on its request's ok result, or a live agent.
                // With no id to follow, the log's pending request still holds it.
                if let Some(id) = request_id(&String::from_utf8_lossy(&o.stdout)) {
                    step(slots, &e.target, Move::Requested(id), now);
                }
                eprintln!("agent-fleet host: queue: spawn requested {}", e.target);
            }
            other => {
                step(slots, &e.target, Move::Failed, now);
                let why = match other {
                    Ok(o) => String::from_utf8_lossy(&o.stderr).trim().to_string(),
                    Err(e) => format!("{e:#}"),
                };
                eprintln!(
                    "agent-fleet host: queue: spawn {} FAILED, retry in 10m: {why}",
                    e.target
                );
            }
        }
    }
    // The line goes before its slot: a stop or a failed write in between keeps the slot, so
    // the line is never taken for a fresh one.
    if !rewrite(&file, &handled) {
        for (target, slot) in &before {
            slots.entry(target.clone()).or_insert_with(|| slot.clone());
        }
    }
    if *slots != before {
        save_slots(&file, slots);
    }
}

/// Take `handled` lines out of the file as it is NOW (a person may have appended during a
/// spawn), through a temp file and a rename so a crash never leaves it half written; false
/// when they are still there.
fn rewrite(file: &Path, handled: &[String]) -> bool {
    if handled.is_empty() {
        return true;
    }
    let mut now = match std::fs::read_to_string(file) {
        Ok(t) => t,
        Err(e) => {
            eprintln!("agent-fleet host: queue: read {}: {e}", file.display());
            return false;
        }
    };
    for l in handled {
        now = drop_line(&now, l);
    }
    let tmp = file.with_extension("tmp");
    if let Err(e) = std::fs::write(&tmp, now).and_then(|_| std::fs::rename(&tmp, file)) {
        eprintln!("agent-fleet host: queue: write {}: {e}", file.display());
        return false;
    }
    true
}

async fn sweep(cfg: SweepCfg, checkout: PathBuf) {
    let mut c = tokio::process::Command::new(&cfg.run[0]);
    c.args(&cfg.run[1..]).current_dir(&checkout);
    match crate::kill::limited(c, Wait::from_secs(15 * 60)).await {
        Ok(o) => {
            let out = String::from_utf8_lossy(&o.stdout);
            for l in out
                .lines()
                .filter(|l| l.starts_with("removed") || l.starts_with("freed"))
            {
                let l = crate::cmdline::without_userinfo(l);
                eprintln!("agent-fleet host: sweep: {l}");
            }
            if !o.status.success() {
                eprintln!(
                    "agent-fleet host: sweep {:?} exited {}: {}",
                    cfg.run,
                    o.status,
                    crate::cmdline::without_userinfo(String::from_utf8_lossy(&o.stderr).trim())
                );
            }
        }
        Err(e) => eprintln!("agent-fleet host: sweep {:?}: {e:#}", cfg.run),
    }
}

/// The one live host that ends `repo`'s record-closed tasks: the first by name of those
/// that reported serving it within the last five minutes. A stale report names a writer
/// that is gone, so it is skipped; two serving hosts then cost no refused write. A skewed
/// clock can pick a second writer — the close names the attempt, so the loser's write is
/// refused on `re`, never applied twice.
fn ends_repo(s: &State, host: &str, repo: &str, now: DateTime<Utc>) -> bool {
    s.hosts
        .iter()
        .filter(|(_, h)| now - h.ts < Duration::minutes(5) && h.repos.iter().any(|r| r == repo))
        .map(|(n, _)| n.as_str())
        .min()
        .is_some_and(|n| n == host)
}

fn fyi_recipients(s: &State, owner: Option<&str>, lead: Option<&str>) -> BTreeSet<String> {
    owner
        .into_iter()
        .chain(lead)
        .filter(|id| s.agents.contains_key(id) && !s.is_root(id))
        .map(str::to_string)
        .collect()
}

/// The `task.record` a task is owed for what the forge told, or none: only a change is written.
/// Open is what a task with no record reads as, so it is written only over an end, dated when
/// it was asked for, the forge giving no date. An end with no date of the forge is not written.
fn record_owed(
    told: Told,
    stands: Option<&TaskRecord>,
    asked: DateTime<Utc>,
) -> Option<TaskRecord> {
    let at = match told.state {
        RecordState::Open => {
            stands.filter(|s| s.state != RecordState::Open)?;
            asked
        }
        _ => told.at?,
    };
    let new = TaskRecord {
        state: told.state,
        at,
    };
    (new.may_follow(stands) && stands != Some(&new)).then_some(new)
}

/// When the records check last asked about each closed task. A restart forgets, and asks again.
type Lately = std::sync::Mutex<HashMap<String, Asked>>;

#[derive(Debug, Clone, Copy)]
struct Asked {
    at: DateTime<Utc>,
    /// The forge did not answer for this record, or gave its end no readable date.
    unread: bool,
}

/// The `free` closed tasks to ask about now: the never asked first, the newest closed first,
/// then the one asked longest ago. One that could not be read waits a day.
fn in_line<T>(
    mut closed: Vec<(T, DateTime<Utc>, Option<Asked>)>,
    now: DateTime<Utc>,
    free: usize,
) -> Vec<T> {
    closed.retain(|(_, _, a)| !a.is_some_and(|a| a.unread && now - a.at < Duration::days(1)));
    closed.sort_by_key(|(_, since, a)| (a.map(|a| a.at), std::cmp::Reverse(*since)));
    closed.into_iter().take(free).map(|c| c.0).collect()
}

/// The pass that makes GitHub the record: for every open task of a repository this host
/// serves, ask what the issue or pull request ended as and write `task.state` for it — a
/// completed issue or merged pull request completes the task, any other close cancels it.
/// What the record itself says goes first, as `task.record`. Both are written only while the
/// task still has the link that was asked about. The end names the current attempt, so a task
/// reassigned meanwhile is left alone. A
/// task the hub would refuse the close of is left untouched — its blockers and people
/// hear of an end that stands, never of a write that failed.
///
/// A query holds [`crate::forge::RECORDS_A_QUERY`] records; what the open tasks leave free is
/// filled with closed tasks whose record has no end, which get a `task.record` and nothing
/// else. No query is sent for them alone.
async fn close_ended(
    host: &Arc<Host>,
    s: &State,
    checkouts: &BTreeMap<String, PathBuf>,
    gh: &str,
    now: DateTime<Utc>,
    lately: &Lately,
) {
    let mut by_repo: BTreeMap<String, Vec<(&String, &crate::state::Task, Record)>> =
        BTreeMap::new();
    for (id, t) in &s.tasks {
        if t.state().is_terminal() {
            continue;
        }
        let Some(rec) = record_of(id, t.url.as_deref(), checkouts) else {
            continue;
        };
        if checkouts.contains_key(&rec.repo)
            && ends_repo(s, &host.cfg.host, &rec.repo, now)
            && crate::forge::to_ask(&rec.repo) == crate::forge::Forge::GitHub
        {
            by_repo
                .entry(rec.repo.clone())
                .or_default()
                .push((id, t, rec));
        }
    }
    // (task id, project, end state, owner, lead) of every task this pass ended.
    type Ended = (String, String, TaskState, Option<String>, Option<String>);
    let mut ended: Vec<Ended> = Vec::new();
    for (repo, mut want) in by_repo {
        let free = want.len().next_multiple_of(crate::forge::RECORDS_A_QUERY) - want.len();
        let asked = lately.lock().map(|m| m.clone()).unwrap_or_default();
        let closed = s
            .tasks
            .iter()
            .filter(|(_, t)| {
                t.state().is_terminal()
                    && t.record
                        .as_ref()
                        .is_none_or(|r| r.state == RecordState::Open)
            })
            .filter_map(|(id, t)| {
                let rec = record_of(id, t.url.as_deref(), checkouts)?;
                (rec.repo == repo).then(|| ((id, t, rec), t.since, asked.get(id).copied()))
            })
            .collect();
        want.extend(in_line(closed, now, free));
        let recs: Vec<u64> = want.iter().map(|(_, _, r)| r.n).collect();
        let got = match crate::forge::record_states(gh, &repo, &recs).await {
            Ok(g) => g,
            Err(e) => {
                eprintln!("agent-fleet host: tasks: {e:#}");
                continue;
            }
        };
        if let Ok(mut m) = lately.lock() {
            for (id, t, rec) in &want {
                if t.state().is_terminal() {
                    let unread = got
                        .get(&rec.n)
                        .is_none_or(|told| told.task_end().is_some() && told.at.is_none());
                    m.insert((*id).clone(), Asked { at: now, unread });
                }
            }
        }
        // A task's link may have changed while the forge was asked: the answer is then about
        // another record. The hub is read again only where there is something to write.
        let writes = want.iter().any(|(_, t, rec)| {
            got.get(&rec.n).is_some_and(|told| {
                (!t.state().is_terminal() && told.task_end().is_some())
                    || record_owed(*told, t.record.as_ref(), now).is_some()
            })
        });
        if !writes {
            continue;
        }
        let fresh = match host.client.state().await {
            Ok(f) => f,
            Err(e) => {
                eprintln!("agent-fleet host: tasks: {e:#}");
                continue;
            }
        };
        for (id, t, rec) in want {
            let Some(told) = got.get(&rec.n).copied() else {
                continue;
            };
            let Some(task) = fresh.tasks.get(id) else {
                continue;
            };
            if record_of(id, task.url.as_deref(), checkouts) != Some(rec) {
                continue;
            }
            if let Some(record) = record_owed(told, task.record.as_ref(), now) {
                let e = Envelope::new(host.actor(), t.project.clone(), Known::TaskRecord(record));
                host.publish(e.task(id.clone())).await;
            }
            let Some(state) = told.task_end().filter(|_| !t.state().is_terminal()) else {
                continue;
            };
            let mut e = Envelope::new(
                host.actor(),
                t.project.clone(),
                Known::TaskState(TaskStateChanged {
                    state,
                    reason: None,
                }),
            )
            .task(id.clone());
            if let Some(re) = t.attempt() {
                e = e.re(re);
            }
            if let Some(why) = s.refuses_task_event(&e.clone().into_event()) {
                eprintln!("agent-fleet host: {id} stays open ({why})");
                continue;
            }
            if host.publish(e).await {
                eprintln!("agent-fleet host: {id} ended by its record ({state:?})");
                // The task's own open blockers resolve once the end stands, as they do
                // for a repo's disconnect and a migrate end.
                for (blocker, _) in s
                    .blockers
                    .iter()
                    .filter(|(_, b)| b.task.as_deref() == Some(id.as_str()))
                {
                    let resolve = Envelope::new(
                        host.actor(),
                        t.project.clone(),
                        Known::BlockerResolved(BlockerResolved {
                            note: Some(format!("{id} ended by its record")),
                        }),
                    )
                    .re(blocker.clone());
                    host.publish(resolve).await;
                }
                let owner = t.owner_or_last_owner().map(str::to_string);
                let lead = t.lead.clone().or_else(|| {
                    t.owner_or_last_owner()
                        .and_then(|o| s.roles.get(o).and_then(|r| r.lead.clone()))
                });
                ended.push((id.clone(), t.project.clone(), state, owner, lead));
            }
        }
    }

    // The pass's recipients hear one summary each, never one tell per task. The root is not a
    // recipient: lead-owned work stays with its live owner or lead.
    let mut summaries: BTreeMap<String, (String, Vec<(String, TaskState)>)> = BTreeMap::new();
    for (id, project, state, owner, lead) in ended {
        for who in fyi_recipients(s, owner.as_deref(), lead.as_deref()) {
            let entry = summaries
                .entry(who)
                .or_insert_with(|| (project.clone(), Vec::new()));
            // One summary per recipient: one that spans projects is stamped with none of them.
            if entry.0 != project {
                entry.0 = "default".into();
            }
            if !entry.1.iter().any(|(seen, _)| seen == &id) {
                entry.1.push((id.clone(), state));
            }
        }
    }
    for (who, (project, tasks)) in summaries {
        let n = tasks.len();
        let shown: Vec<String> = tasks
            .iter()
            .take(20)
            .map(|(id, state)| format!("{id} ({state:?})"))
            .collect();
        let mut list = shown.join(", ");
        if n > shown.len() {
            list.push_str(&format!(", +{} more", n - shown.len()));
        }
        let text = if n == 1 {
            format!("{list} ended by its record")
        } else {
            format!("{n} tasks ended by their record: {list}")
        };
        let reference = if n == 1 {
            tasks[0].0.clone()
        } else {
            "record-check".into()
        };
        let tell = Envelope::new(
            host.actor(),
            project,
            Known::MsgSent(MsgSent {
                to: who,
                kind: "FYI".into(),
                reference,
                text,
                closes: Vec::new(),
                group: None,
                answer_by: None,
            }),
        );
        host.publish(tell).await;
    }
}

/// Whether an `on = "<host>"` key names this host; a name that is not it is logged once, since
/// a typo would otherwise stop the queue or the sweep on every host without a word.
fn on_here(on: &Option<String>, host: &Host, what: &str, repo: &str, seen: &mut Seen) -> bool {
    match on {
        Some(h) if *h != host.cfg.host => {
            if seen.warned.insert(format!("{what}:{repo}")) {
                eprintln!(
                    "agent-fleet host: chores {repo}: {what} is for host {h:?}, this one is {:?}: skipped",
                    host.cfg.host
                );
            }
            false
        }
        _ => true,
    }
}

/// One pass over every project checkout this host knows. Cheap when nothing is configured.
pub async fn serve(host: &Arc<Host>, s: &State, seen: &mut Seen) {
    let now = Utc::now();
    if seen.last.is_some_and(|t| now - t < EVERY) {
        return;
    }
    seen.last = Some(now);
    let checkouts = match host.cfg.checkouts_now() {
        Ok(c) => c,
        Err(e) => {
            eprintln!("agent-fleet host: chores: checkouts: {e:#}");
            return;
        }
    };
    // The records check talks to GitHub and the hub: off the loop, one pass at a time.
    if seen
        .checking
        .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
        .is_ok()
    {
        let flag = seen.checking.clone();
        let (h, s2, co) = (host.clone(), s.clone(), checkouts.clone());
        let gh = crate::forge::program();
        let lately = seen.lately.clone();
        tokio::spawn(async move {
            close_ended(&h, &s2, &co, &gh, now, &lately).await;
            flag.store(false, Ordering::SeqCst);
        });
    }
    for (repo, dir) in checkouts {
        let fc = match crate::fleet_config::load_in(&dir, host.cfg.config_dir.as_deref()) {
            Ok((fc, _)) => fc,
            Err(e) => {
                eprintln!("agent-fleet host: chores: {repo}: {e:#}");
                continue;
            }
        };
        let c = &fc.chores;
        // Typing into an agent is a stuck action: only under `host --stuck-act`.
        if let Some(n) = c.nudge.as_ref().filter(|_| host.cfg.stuck_act) {
            nudge(host, s, &repo, n, seen, now).await;
        }
        if let Some(q) = c
            .queue
            .as_ref()
            .filter(|q| on_here(&q.on, host, "queue", &repo, seen))
        {
            // Seats of the optional limit profile for THIS repo, as `spawn` counts them: live
            // agents plus requests not yet answered. Without one, `spawn` checks the cap of
            // the profile its rules pick.
            let free = q.profile.as_ref().map_or(1, |lp| {
                let cap = fc.profiles.get(lp).and_then(|p| p.cap).unwrap_or(0) as usize;
                let used = holders(s, now)
                    .iter()
                    .filter(|sp| sp.request.repo == repo && &sp.request.profile == lp)
                    .count();
                cap.saturating_sub(used)
            });
            // One spawn per pass: a hung `spawn` must not hold the host's loop for long.
            let seats = free.min(1);
            match crate::cmdline::this_exe() {
                Ok(exe) => {
                    let gh = crate::forge::program();
                    queue(s, q, seats, &dir, seen, &Bins { exe, gh }, now).await;
                }
                Err(e) => eprintln!("agent-fleet host: queue: no own binary to spawn with: {e}"),
            }
        }
        let watches: Vec<_> = c
            .watch
            .iter()
            .filter(|(n, w)| on_here(&w.on, host, &format!("watch {n}"), &repo, seen))
            .map(|(n, w)| (n.clone(), w.clone()))
            .collect();
        if !watches.is_empty() {
            let (h, seen_w, project) = (host.clone(), seen.watched.clone(), repo.clone());
            tokio::spawn(async move {
                for (name, w) in watches {
                    let Some(now) = read_watch(&w).await else {
                        continue;
                    };
                    if seen_w
                        .lock()
                        .is_ok_and(|mut m| unchanged(&mut m, &project, &name, &now))
                    {
                        continue;
                    }
                    h.publish(Envelope::new(
                        h.actor(),
                        project.clone(),
                        Known::WatchReported(crate::event::WatchReported {
                            host: h.cfg.host.clone(),
                            name,
                            ok: now.0,
                            line: now.1,
                        }),
                    ))
                    .await;
                }
            });
        }
        if let Some(sw) = c
            .sweep
            .as_ref()
            .filter(|w| on_here(&w.on, host, "sweep", &repo, seen))
        {
            let due = seen
                .swept
                .get(&repo)
                .is_none_or(|t| now - *t >= Duration::minutes(sw.every_min as i64));
            if due
                && seen
                    .sweeping
                    .lock()
                    .is_ok_and(|mut r| r.insert(repo.clone()))
            {
                seen.swept.insert(repo.clone(), now);
                let (running, key) = (seen.sweeping.clone(), repo.clone());
                let (sw, dir) = (sw.clone(), dir.clone());
                tokio::spawn(async move {
                    let extra = sw
                        .also
                        .iter()
                        .map(|d| crate::tmpdir::expand(d))
                        .collect::<Vec<_>>();
                    sweep(sw.clone(), dir).await;
                    for d in extra {
                        sweep(sw.clone(), d).await;
                    }
                    if let Ok(mut r) = running.lock() {
                        r.remove(&key);
                    }
                });
            }
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn watches_of_one_name_in_two_repositories_are_each_written_once() {
        let (mut m, down) = (super::Watched::new(), (false, "failed".to_string()));
        assert!(!super::unchanged(&mut m, "o/a", "n", &down));
        assert!(!super::unchanged(&mut m, "o/b", "n", &down));
        assert!(super::unchanged(&mut m, "o/a", "n", &down));
    }

    use super::*;

    /// #2714: a reader of several lines gives the nudge's text and the box's text alike, and
    /// a program with no reader, or one that reads placeholders, is not held by what it says.
    #[test]
    fn a_nudge_compares_both_readers_and_knows_a_program_without_one() {
        use crate::program::screen;
        let rule = "─".repeat(14);
        let shown = format!(
            "{rule}\n❭ fix the bug\n  and then the test\n{rule}\nSWE · Context: 1 / 2 tokens\n"
        );
        let saw = screen::queued_text(&shown).unwrap();
        let held = screen::box_text("devin", &format!("\u{1b}[0m{shown}")).unwrap();
        assert!(Expect::Unsent(&saw).met(true, Some(Some(InBox::Text(held)))));

        assert!(!screen::box_reader("cursor") && screen::box_reader("agy"));
        assert!(!screen::box_tells_text("agy") && screen::box_tells_text("claude"));
        assert!(Expect::Unsent("fix it").met(false, Some(None)));
        assert!(Expect::Hung.met(false, Some(Some(InBox::Text("placeholder".into())))));
        assert!(!Expect::Hung.met(false, Some(Some(InBox::SessionList))));
        assert!(!Expect::Empty.met(false, None));
    }

    /// #2714: words an Escape cleared are owed until sent, for `RESEND_TRIES` passes.
    #[test]
    fn a_held_resend_is_owed_and_bounded() {
        let t = |m| Utc::now() + Duration::minutes(m);
        let (mut at, lost) = after_resend(Nudge::Clear, "fix it", Step::Held, t(0));
        assert!(!lost);
        for m in 1..=i64::from(RESEND_TRIES) {
            let (to, act) = next_nudge(&at, None, t(m));
            assert_eq!(act, Some(Act::Resend("fix it".into())));
            at = after_resend(to, "fix it", Step::Held, t(m)).0;
        }
        let (to, act) = next_nudge(&at, None, t(10));
        assert_eq!((to, act), (Nudge::Clear, Some(Act::Lost)));
        let sent = after_resend(at.clone(), "fix it", Step::Sent, t(10));
        assert_eq!(sent, (Nudge::Clear, false));
        assert_eq!(
            after_resend(at, "fix it", Step::Unknown, t(10)),
            (Nudge::Clear, true)
        );
    }

    #[test]
    fn a_nudge_types_only_over_what_it_expects_in_the_box() {
        let held = |t: &str| Some(Some(InBox::Text(t.into())));
        let list = || Some(Some(InBox::SessionList));
        let saw = Expect::Unsent("fix the bug");
        assert!(saw.met(true, held("fixthebug")));
        for other in [
            held("fixthebugnow"),
            held("queued"),
            Some(None),
            list(),
            None,
        ] {
            assert!(!saw.met(true, other));
        }
        let unread = Expect::Unsent("");
        assert!(unread.met(true, Some(None)) && unread.met(true, held("queued")));
        assert!(!unread.met(true, held("half")) && !unread.met(true, None));
        assert!(Expect::Empty.met(true, Some(None)));
        for other in [held("x"), list(), None] {
            assert!(!Expect::Empty.met(true, other));
        }
        // A hung program may show no box: only what is seen there stops its Escape.
        assert!(Expect::Hung.met(true, None) && Expect::Hung.met(true, Some(None)));
        assert!(!Expect::Hung.met(true, held("x")) && !Expect::Hung.met(true, list()));
    }

    #[test]
    fn the_pr_form_of_a_forge_that_numbers_apart_is_no_queue_entry() {
        let aliases = BTreeMap::from([("app-".to_string(), "team/app".to_string())]);
        assert!(!is_target("team/app#pr2"));
        assert_eq!(alias_target("app-pr2", &aliases), None);
    }

    fn t(min: i64) -> DateTime<Utc> {
        "2026-11-21T10:00:00Z".parse::<DateTime<Utc>>().unwrap() + Duration::minutes(min)
    }

    /// #1225: a spinner that does not move over a wait the fleet can see is no hang.
    #[test]
    fn a_held_agent_waits_and_is_not_unhung() {
        let now = Utc::now();
        let id = "agent:h/s/a";
        let mut s = State::default();
        s.agents.insert(
            id.into(),
            crate::state::Agent {
                host: "h".into(),
                kind: Some("devin".into()),
                pane: None,
                state: AgentState::Working,
                since: now,
                worked: None,
                finished: None,
                usage: None,
                session: String::new(),
                life: String::new(),
                bg_job: false,
            },
        );
        let waiting = |s: &State| waits(s, id, &s.agents[id], "thinking (esc to interrupt)", now);
        assert!(!waiting(&s));
        s.tasks.insert(
            "t".into(),
            crate::state::task_for_test(
                "p",
                "t",
                crate::event::TaskState::Working,
                Some(id.into()),
                now,
            ),
        );
        s.blockers.insert(
            "b".into(),
            crate::state::Blocker {
                agent: None,
                task: Some("t".into()),
                what: "the build".into(),
                owner: None,
                unblocks_when: None,
                wake_at: None,
                pid: None,
                started: None,
                by: id.into(),
                since: now,
                woken: None,
            },
        );
        assert!(waiting(&s));
    }

    #[test]
    fn sweep_also_lists_more_checkouts() {
        let c: crate::fleet_config::ChoresConfig =
            toml::from_str("[sweep]\nrun = [\"x\"]\nalso = [\"/a\", \"~/b\"]").unwrap();
        assert_eq!(c.sweep.unwrap().also, ["/a", "~/b"]);
    }

    #[test]
    fn a_log_is_bad_by_its_last_line_only_and_a_unit_only_when_failed() {
        let (ok, l) = judge_log("refused: dirty tree\nok pulled\n\n", "refused");
        assert!(ok && l == "ok pulled");
        let (ok, l) = judge_log("ok\nrefused: dirty tree\n", "refused");
        assert!(!ok && l == "refused: dirty tree");
        assert_eq!(judge_log("", "refused"), (true, String::new()));
        assert!(!judge_unit("ActiveState=failed\nResult=exit-code\n").0);
        assert!(judge_unit("ActiveState=inactive\nResult=success\n").0);
    }

    #[test]
    fn a_watch_names_a_log_with_bad_or_a_unit_alone() {
        let c = |t: &str| {
            toml::from_str::<crate::fleet_config::ChoresConfig>(t)
                .unwrap()
                .check(&BTreeMap::new())
        };
        assert!(c("[watch.a]\nlog = \"~/x.log\"\nbad = \"refused\"").is_ok());
        assert!(c("[watch.a]\nunit = \"u\"").is_ok());
        assert!(c("[watch.a]\nlog = \"x\"").is_err());
        assert!(c("[watch.a]\nunit = \"u\"\nlog = \"x\"\nbad = \"b\"").is_err());
        assert!(c("[watch.a]").is_err());
    }

    const BOX: &str = "────────────────────────────────────────\n ❭ fix the login test\n────────────────────────────────────────\nModel: x  Context: 1 / 2 tokens (3%)";
    const QUEUED: &str = "  ○ fix the login test\n────────────────────────────────────────\n ❭ Press Enter to send queued\n────────────────────────────────────────\nModel: x  Context: 1 / 2 tokens (3%)";

    #[test]
    fn queue_lines_are_issue_refs_only() {
        let q = "# waiting\na/b#12\n\nmac/%4\na/b#13 docs only  \nnot a ref\n";
        let e = parse_queue(q, &BTreeMap::new());
        assert_eq!(e.len(), 2);
        assert_eq!(e[0].target, "a/b#12");
        assert_eq!(e[0].scope, None);
        assert_eq!(e[1].target, "a/b#13");
        assert_eq!(e[1].scope.as_deref(), Some("docs only"));
    }

    #[test]
    fn aliases_turn_short_names_into_issue_refs_longest_prefix_first() {
        let a: BTreeMap<String, String> = [
            ("dv-".to_string(), "o/app".to_string()),
            ("dv-x-".to_string(), "o/other".to_string()),
        ]
        .into();
        let e = parse_queue("dv-12 scope\ndv-x-7\ndv-x\ndv-1a\nmac/%3\n", &a);
        let got: Vec<(&str, Option<&str>)> = e
            .iter()
            .map(|e| (e.target.as_str(), e.scope.as_deref()))
            .collect();
        assert_eq!(got, [("o/app#12", Some("scope")), ("o/other#7", None)]);
        // the line is kept as written, so it can be removed from the file
        assert_eq!(e[0].line, "dv-12 scope");
        // a short name names the agent and branch; a full ref leaves the default
        assert_eq!(e[1].name.as_deref(), Some("dv-x-7"));
        assert_eq!(parse_queue("a/b#1", &a)[0].name, None);
    }

    #[test]
    fn drop_line_removes_one_line_and_keeps_the_rest() {
        let q = "# c\na/b#1\na/b#2 x\na/b#1\n";
        assert_eq!(drop_line(q, "a/b#1"), "# c\na/b#2 x\na/b#1\n");
        assert_eq!(drop_line(q, "zzz"), q);
    }

    #[test]
    fn pick_spawns_only_free_seats_and_drops_live_issues() {
        let e = parse_queue("a/b#1\na/b#2\na/b#3\na/b#2\n", &BTreeMap::new());
        let live: HashSet<String> = ["a/b#1".to_string()].into();
        let p = pick(&e, &live, &HashSet::new(), 1);
        assert_eq!(p.drop.len(), 1);
        assert_eq!(p.spawn.len(), 1);
        assert_eq!(p.spawn[0].target, "a/b#2");
        assert!(pick(&e, &live, &HashSet::new(), 0).spawn.is_empty());
        // a request in flight neither spawns again nor leaves the queue
        let flying: HashSet<String> = ["a/b#2".to_string()].into();
        let p = pick(&e, &live, &flying, 2);
        assert_eq!(p.spawn.len(), 1);
        assert_eq!(p.spawn[0].target, "a/b#3");
        assert_eq!(p.drop.len(), 1);
    }

    #[test]
    fn holders_are_live_agents_and_fresh_requests_on_any_host() {
        let req = |agent: &str, host: &str| crate::event::SpawnRequested {
            class: None,
            estimate: None,
            role: None,
            expect: None,
            name: agent.into(),
            agent: format!("agent:h/s/{agent}"),
            host: host.into(),
            session: "s".into(),
            repo: "o/r".into(),
            issue: Some(1),
            branch: agent.into(),
            profile: "p".into(),
            brief: String::new(),
            level: None,
            lead: None,
            worktree: None,
            replaces: None,
            handoff: None,
            takes_name: None,
            in_place: false,
            mcp: Vec::new(),
            needs: None,
            why: String::new(),
        };
        let mut st = State::default();
        for (id, host, age) in [("fresh", "h", 1), ("stale", "h", 30), ("other", "x", 1)] {
            st.spawns.insert(
                id.into(),
                crate::state::Spawn::requested(
                    req(id, host),
                    String::new(),
                    String::new(),
                    t(-age),
                ),
            );
        }
        let h = holders(&st, t(0));
        let names: Vec<&str> = h.iter().map(|s| s.request.name.as_str()).collect();
        assert_eq!(names, ["fresh", "other"]);
    }

    #[test]
    fn spawn_args_carry_scope_and_name_but_leave_profile_and_host_to_the_rules() {
        let cfg: QueueCfg = toml::from_str(
            "file = \"q\"\nprofile = \"d\"\nspawn_host = \"b\"\nas = \"agent:h/s/lead\"",
        )
        .unwrap();
        let a: BTreeMap<String, String> = [("dv-".to_string(), "o/r".to_string())].into();
        let e = &parse_queue("dv-5 docs only\no/r#6", &a);
        let want: Vec<String> = [
            "spawn",
            "o/r#5",
            "--no-wait",
            "--no-queue",
            "--scope",
            "docs only",
            "--name",
            "dv-5",
            "--branch",
            "dv-5",
            "--as",
            "agent:h/s/lead",
        ]
        .map(String::from)
        .into();
        assert_eq!(spawn_args(&e[0], &cfg), want);
        assert!(!want.iter().any(|w| w == "--profile" || w == "--host"));
        let plain = spawn_args(&e[1], &cfg);
        assert!(!plain.contains(&"--name".to_string()));
        // without `as` no --as is passed (the environment may name the agent)
        let bare: QueueCfg = toml::from_str("file = \"q\"").unwrap();
        assert!(bare.profile.is_none());
        assert!(!spawn_args(&e[1], &bare).contains(&"--as".to_string()));
    }

    #[test]
    fn a_failed_or_expired_request_cools_its_issue_and_a_pending_one_is_not_live() {
        let spawn = |agent: &str, issue: u64, result: Option<bool>, since: i64| {
            let req = crate::event::SpawnRequested {
                class: None,
                estimate: None,
                role: None,
                expect: None,
                name: agent.into(),
                agent: format!("agent:h/s/{agent}"),
                host: "h".into(),
                session: "s".into(),
                repo: "o/r".into(),
                issue: Some(issue),
                branch: agent.into(),
                profile: "p".into(),
                brief: String::new(),
                level: None,
                lead: None,
                worktree: None,
                replaces: None,
                handoff: None,
                takes_name: None,
                in_place: false,
                mcp: Vec::new(),
                needs: None,
                why: String::new(),
            };
            crate::state::Spawn::requested(req, String::new(), String::new(), t(since))
                .with_answer_for_test(
                    result.map(|ok| crate::event::SpawnResult {
                        branch: None,
                        agent: agent.into(),
                        ok,
                        pane: None,
                        worktree: None,
                        error: None,
                        model: None,
                    }),
                    result.map(|_| t(since + 1)),
                )
        };
        let mut st = State::default();
        for (k, sp) in [
            ("recent-fail", spawn("a", 1, Some(false), -3)),
            ("old-fail", spawn("b", 2, Some(false), -30)),
            ("ok", spawn("c", 3, Some(true), -3)),
            ("pending", spawn("d", 4, None, -1)),
            ("expired-silent", spawn("e", 5, None, -20)),
            ("long-expired", spawn("f", 6, None, -60)),
        ] {
            st.spawns.insert(k.into(), sp);
        }
        let cold = cooling(&st, t(0));
        // failed 3 min ago, ok 3 min ago (agent gone), unanswered past 15 min by 5 min
        let want: HashSet<String> = ["o/r#1", "o/r#3", "o/r#5"].map(String::from).into();
        assert_eq!(cold, want);
        let (live, pending) = issue_sets(&st, t(0));
        assert!(live.is_empty());
        assert_eq!(pending, ["o/r#4".to_string()].into());
    }

    fn requested(id: &str) -> Slot {
        Slot::Requested {
            spawn: id.into(),
            at: t(0),
        }
    }

    #[test]
    fn a_queue_slot_moves_only_by_its_table_and_its_own_spawn() {
        let answer = |re, ok| Move::Answered { re, ok, at: t(1) };
        let req = requested("S1");
        let cool = Slot::Cooling { until: t(10) };
        let go = |cur, mv: Move, now| next(cur, &mv, t(now));
        assert_eq!(
            go(None, Move::Requested("S1"), 0),
            Some(Next::Slot(Some(req.clone())))
        );
        assert_eq!(
            go(None, Move::Failed, 0),
            Some(Next::Slot(Some(cool.clone())))
        );
        assert_eq!(go(Some(&req), answer("S1", true), 1), Some(Next::Done));
        assert_eq!(
            go(Some(&req), answer("S1", false), 1),
            Some(Next::Slot(Some(Slot::Cooling { until: t(11) })))
        );
        // another request's answer, a second request, and a requeue before time are refused
        assert_eq!(go(Some(&req), answer("S0", true), 1), None);
        assert_eq!(go(Some(&req), Move::Requested("S2"), 1), None);
        assert_eq!(go(Some(&cool), Move::Requested("S2"), 1), None);
        assert_eq!(go(Some(&cool), Move::Tick, 9), None);
        assert_eq!(go(Some(&cool), Move::Tick, 10), Some(Next::Slot(None)));
        // silent past REQUEST_MAX_AGE cools from the moment it expired
        assert_eq!(go(Some(&req), Move::Tick, 14), None);
        assert_eq!(
            go(Some(&req), Move::Tick, 15),
            Some(Next::Slot(Some(Slot::Cooling { until: t(25) })))
        );
    }

    #[test]
    fn an_answered_ok_request_drops_its_line_even_with_the_agent_gone() {
        let mut slots = Slots::from([("o/r#1".to_string(), requested("S1"))]);
        let mut st = State::default();
        st.spawns.insert(
            "S1".into(),
            serde_json::from_value(serde_json::json!({
                "request": {"name": "a", "agent": "agent:h/s/a", "host": "h", "session": "s",
                    "repo": "o/r", "issue": 1, "branch": "a", "profile": "p", "brief": "",
                    "why": ""},
                "by": "", "project": "", "since": t(0), "answered": t(1),
                "result": {"agent": "a", "ok": true}
            }))
            .unwrap(),
        );
        assert_eq!(settle(&mut slots, &st, t(2)), ["o/r#1".to_string()]);
        assert!(slots.is_empty());
    }

    #[tokio::test]
    async fn a_queue_pass_keeps_its_request_across_a_restart_and_waits_for_it() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("q");
        std::fs::write(&file, "o/r#1\n").unwrap();
        let ran = dir.path().join("ran");
        let script = |name: &str, body: String| {
            let p = dir.path().join(name);
            crate::write_script(&p, &format!("#!/bin/sh\n{body}\n"));
            p
        };
        let bins = Bins {
            exe: script(
                "fleet",
                format!("echo x >> {}; echo spawn.requested S1", ran.display()),
            ),
            gh: script("gh", r#"echo '{"state":"OPEN"}'"#.into())
                .display()
                .to_string(),
        };
        let cfg: QueueCfg = toml::from_str(&format!(
            "file = {:?}\nprofile = \"d\"",
            file.display().to_string()
        ))
        .unwrap();
        for now in [t(0), t(1)] {
            // a fresh `Seen` is a restarted host
            let mut seen = Seen::default();
            queue(
                &State::default(),
                &cfg,
                1,
                dir.path(),
                &mut seen,
                &bins,
                now,
            )
            .await;
        }
        assert_eq!(std::fs::read_to_string(&ran).unwrap().lines().count(), 1);
        assert_eq!(
            load_slots(&file),
            Slots::from([("o/r#1".into(), requested("S1"))])
        );
    }

    /// The agent finished and retired before any pass saw it live: its request's ok result
    /// still takes the line, so it is not spawned again.
    #[tokio::test]
    async fn a_line_whose_agent_already_retired_leaves_the_file_unspawned() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("q");
        std::fs::write(&file, "o/r#1\n").unwrap();
        save_slots(&file, &Slots::from([("o/r#1".into(), requested("S1"))]));
        let mut st = State::default();
        st.spawns.insert(
            "S1".into(),
            serde_json::from_value(serde_json::json!({
                "request": {"name": "a", "agent": "agent:h/s/a", "host": "h", "session": "s",
                    "repo": "o/r", "issue": 1, "branch": "a", "profile": "p", "brief": "",
                    "why": ""},
                "by": "", "project": "", "since": t(0), "answered": t(1),
                "result": {"agent": "a", "ok": true}
            }))
            .unwrap(),
        );
        let cfg: QueueCfg = toml::from_str(&format!(
            "file = {:?}\nprofile = \"d\"",
            file.display().to_string()
        ))
        .unwrap();
        // no program to run: nothing may be spawned
        let bins = Bins {
            exe: dir.path().join("none"),
            gh: "none".into(),
        };
        let mut seen = Seen::default();
        queue(&st, &cfg, 1, dir.path(), &mut seen, &bins, t(60)).await;
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "");
        assert!(load_slots(&file).is_empty());
    }

    #[test]
    fn a_failed_answer_cools_and_keeps_the_line_and_an_unanswered_one_waits() {
        let spawn = |answered: serde_json::Value, result: serde_json::Value| {
            serde_json::from_value::<crate::state::Spawn>(serde_json::json!({
                "request": {"name": "a", "agent": "agent:h/s/a", "host": "h", "session": "s",
                    "repo": "o/r", "issue": 1, "branch": "a", "profile": "p", "brief": "",
                    "why": ""},
                "by": "", "project": "", "since": t(0), "answered": answered, "result": result
            }))
            .unwrap()
        };
        let mut slots = Slots::from([("o/r#1".to_string(), requested("S1"))]);
        let mut st = State::default();
        st.spawns.insert(
            "S1".into(),
            spawn(serde_json::Value::Null, serde_json::Value::Null),
        );
        assert!(settle(&mut slots, &st, t(2)).is_empty());
        assert_eq!(slots["o/r#1"], requested("S1"));
        st.spawns.insert(
            "S1".into(),
            spawn(
                serde_json::json!(t(2)),
                serde_json::json!({"agent": "a", "ok": false}),
            ),
        );
        assert!(settle(&mut slots, &st, t(3)).is_empty());
        assert_eq!(slots["o/r#1"], Slot::Cooling { until: t(12) });
    }

    #[test]
    fn a_spawns_printed_id_is_read_back() {
        assert_eq!(
            request_id("task.created X\nspawn.requested 01A spooled (x)\n"),
            Some("01A")
        );
        assert_eq!(request_id("nothing"), None);
    }

    #[test]
    fn config_needs_a_capped_known_profile() {
        let c: crate::fleet_config::ChoresConfig =
            toml::from_str("[queue]\nfile = \"q\"\nprofile = \"d\"").unwrap();
        assert!(c.check(&BTreeMap::new()).unwrap_err().contains("unknown"));
        let s: crate::fleet_config::ChoresConfig = toml::from_str("[sweep]\nrun = []").unwrap();
        assert!(s.check(&BTreeMap::new()).is_err());
        assert!(
            toml::from_str::<crate::fleet_config::ChoresConfig>(
                "[sweep]\nrun = [\"x\"]\nbogus = 1"
            )
            .is_err()
        );
        let h: crate::fleet_config::ChoresConfig = toml::from_str(
            "[queue]\nfile = \"q\"\nprofile = \"d\"\non = \"a\"\nspawn_host = \"b\"\n[sweep]\nrun = [\"x\"]\non = \"a\"",
        )
        .unwrap();
        assert_eq!(h.queue.unwrap().spawn_host.as_deref(), Some("b"));
        assert_eq!(h.sweep.unwrap().on.as_deref(), Some("a"));
    }

    #[test]
    fn classifies_what_a_screen_asks() {
        assert!(matches!(
            classify(BOX, &[]),
            Some(Sight::Unsent { busy: false, .. })
        ));
        match classify(QUEUED, &[]) {
            Some(Sight::Unsent { text, busy }) => {
                assert!(busy);
                assert_eq!(text, "fix the login test");
            }
            o => panic!("{o:?}"),
        }
        assert_eq!(
            classify("x\nRate limit hit, resets in ~7 minutes", &[]),
            Some(Sight::RateLimit(Duration::minutes(7)))
        );
        assert_eq!(classify("Something went wrong", &[]), Some(Sight::Stopped));
        assert_eq!(classify("all fine\n$ ", &[]), None);
        let hint = vec!["Never put secrets".to_string()];
        assert!(classify("Never put secrets here", &hint).is_some());
        assert!(classify("Never put secrets here", &[]).is_none());
    }

    #[test]
    fn enter_twice_then_one_esc_resend_then_blocked() {
        let mut n = Nudger::default();
        assert_eq!(n.step(BOX, &[], t(-1)), None); // first sighting only waits
        assert_eq!(n.step(BOX, &[], t(0)), Some(Act::Enter));
        // too soon for another Enter
        assert_eq!(n.step(BOX, &[], t(0)), None);
        assert_eq!(n.step(BOX, &[], t(1)), Some(Act::Enter));
        assert_eq!(
            n.step(BOX, &[], t(2)),
            Some(Act::EscResend("fix the login test".into()))
        );
        // #2566: the box's words stay out of the tell.
        let said = n.step(BOX, &[], t(3));
        assert!(
            matches!(&said, Some(Act::Blocked(why)) if !why.contains("login")),
            "{said:?}"
        );
        // one BLOCKED per 10 minutes
        assert_eq!(n.step(BOX, &[], t(4)), None);
        assert!(matches!(n.step(BOX, &[], t(14)), Some(Act::Blocked(_))));
        // a clear screen starts over
        assert_eq!(n.step("$ ", &[], t(15)), None);
        assert_eq!(n.step(BOX, &[], t(16)), None);
        assert_eq!(n.step(BOX, &[], t(17)), Some(Act::Enter));
    }

    #[test]
    fn a_new_unsent_text_starts_its_own_count() {
        let mut n = Nudger::default();
        let other = BOX.replace("fix the login test", "bump the version");
        assert_eq!(n.step(BOX, &[], t(0)), None);
        assert_eq!(n.step(BOX, &[], t(1)), Some(Act::Enter));
        assert_eq!(n.step(BOX, &[], t(2)), Some(Act::Enter));
        assert_eq!(n.step(&other, &[], t(3)), None);
        assert_eq!(n.step(&other, &[], t(4)), Some(Act::Enter));
    }

    #[test]
    fn a_failed_send_does_not_advance_the_nudge() {
        let mut n = Nudger::default();
        n.step(BOX, &[], t(0));
        let before = n.nudge.clone();
        assert_eq!(n.step(BOX, &[], t(1)), Some(Act::Enter));
        n.nudge = before;
        assert_eq!(n.step(BOX, &[], t(2)), Some(Act::Enter));
    }

    #[test]
    fn drop_line_handles_crlf_and_rewrite_keeps_late_appends() {
        assert_eq!(drop_line("a/b#1\r\na/b#2\r\n", "a/b#1"), "a/b#2\r\n");
        let f = std::env::temp_dir().join(format!("chores-q-{}", std::process::id()));
        std::fs::write(&f, "a/b#1\na/b#2\n").unwrap();
        rewrite(&f, &["a/b#1".to_string()]);
        assert_eq!(std::fs::read_to_string(&f).unwrap(), "a/b#2\n");
        std::fs::remove_file(&f).unwrap();
    }

    #[test]
    fn rate_limit_units_and_a_second_block_after_recovery() {
        assert_eq!(
            classify("Rate limit, resets in 2 hours", &[]),
            Some(Sight::RateLimit(Duration::minutes(120)))
        );
        let mut n = Nudger::default();
        n.step(BOX, &[], t(-1)); // first sighting only waits
        n.step(BOX, &[], t(0));
        n.step(BOX, &[], t(1));
        n.step(BOX, &[], t(2));
        assert!(matches!(n.step(BOX, &[], t(3)), Some(Act::Blocked(_))));
        n.step("$ ", &[], t(4));
        n.step(BOX, &[], t(4)); // first sighting waits
        n.step(BOX, &[], t(5));
        n.step(BOX, &[], t(6));
        n.step(BOX, &[], t(7));
        assert!(matches!(n.step(BOX, &[], t(8)), Some(Act::Blocked(_))));
    }

    #[test]
    fn limit_or_error_text_on_a_working_agent_is_not_a_stop() {
        let mut n = Nudger {
            working: true,
            ..Nudger::default()
        };
        assert_eq!(n.step("Something went wrong", &[], t(0)), None);
        assert_eq!(n.step("Rate limit, resets in 1 minute", &[], t(9)), None);
        n.working = false;
        assert_eq!(
            n.step("Something went wrong", &[], t(10)),
            Some(Act::Continue)
        );
    }

    #[test]
    fn a_busy_queue_never_gets_an_escape() {
        let mut n = Nudger::default();
        n.step(QUEUED, &[], t(-1)); // first sighting only waits
        n.step(QUEUED, &[], t(0));
        n.step(QUEUED, &[], t(1));
        assert!(matches!(n.step(QUEUED, &[], t(2)), Some(Act::Blocked(_))));
    }

    #[test]
    fn an_unreadable_prompt_is_blocked_not_retyped() {
        let mut n = Nudger::default();
        n.step("Never put it anywhere", &["Never put".to_string()], t(-1)); // first sighting only waits
        let hint = vec!["Never put".to_string()];
        let s = "Never put it anywhere";
        n.step(s, &hint, t(0));
        n.step(s, &hint, t(1));
        assert!(matches!(n.step(s, &hint, t(2)), Some(Act::Blocked(_))));
    }

    #[test]
    fn rate_limit_waits_for_the_reset_then_continues_once() {
        let mut n = Nudger::default();
        let s = "Rate limit, resets in 3 minutes";
        assert_eq!(n.step(s, &[], t(0)), None);
        assert_eq!(n.step(s, &[], t(2)), None);
        assert_eq!(n.step(s, &[], t(3)), Some(Act::Continue));
        assert_eq!(n.step(s, &[], t(4)), None);
    }

    #[test]
    fn stopped_gets_a_continue_every_five_minutes() {
        let mut n = Nudger::default();
        assert_eq!(
            n.step("Something went wrong", &[], t(0)),
            Some(Act::Continue)
        );
        assert_eq!(n.step("Something went wrong", &[], t(4)), None);
        assert_eq!(
            n.step("Something went wrong", &[], t(5)),
            Some(Act::Continue)
        );
    }

    #[test]
    fn a_frozen_spinner_is_unhung_after_fifteen_minutes() {
        let mut n = Nudger::default();
        let at =
            |m: i64, s: i64| format!("⠋ thinking · {m}m {s}s (esc to interrupt)\nworking on x");
        assert_eq!(n.step(&at(1, 5), &[], t(0)), None);
        // only the timer moves
        assert_eq!(n.step(&at(10, 5), &[], t(9)), None);
        assert_eq!(n.step(&at(16, 5), &[], t(15)), Some(Act::Unhang));
        // a screen that changes restarts the clock
        let mut n = Nudger::default();
        n.step(&at(1, 5), &[], t(0));
        n.step("⠋ thinking (esc to interrupt)\nnow on y", &[], t(10));
        assert_eq!(
            n.step("⠋ thinking (esc to interrupt)\nnow on y", &[], t(20)),
            None
        );
    }

    #[test]
    fn the_first_live_serving_host_writes() {
        let now = t(0);
        let host = |name: &str, repos: &[&str], ago: i64| {
            (
                name.to_string(),
                serde_json::from_value::<crate::state::Host>(serde_json::json!({
                    "disk_free": 0, "disk_total": 0, "agents": 0,
                    "ts": now - Duration::minutes(ago), "repos": repos,
                }))
                .unwrap(),
            )
        };
        let mut s = State::default();
        for (n, h) in [
            host("a", &["o/r"], 0),
            host("b", &["o/r"], 0),
            host("c", &["o/r"], 10),
            host("d", &["o/q"], 0),
        ] {
            s.hosts.insert(n, h);
        }
        assert!(ends_repo(&s, "a", "o/r", now), "first live writer");
        assert!(!ends_repo(&s, "b", "o/r", now));
        assert!(
            !ends_repo(&s, "c", "o/r", now),
            "a stale report writes nothing"
        );
        assert!(ends_repo(&s, "d", "o/q", now));
        assert!(!ends_repo(&s, "d", "o/r", now), "does not serve it");
    }

    struct Ending {
        dir: tempfile::TempDir,
        seed: crate::client::Client,
        server: tokio::task::JoinHandle<()>,
        host: Arc<Host>,
        checkouts: BTreeMap<String, PathBuf>,
    }

    const AGENT: &str = "agent:h/s/w";
    const LEAD: &str = "agent:h/s/lead";

    /// A real hub with `task:p/1` to `3` of `o/p` assigned, the first blocked, and its host.
    async fn three_tasks() -> Ending {
        use crate::event::{AgentUp, BlockerRaised, HostHealth, TaskAssigned};
        let dir = tempfile::tempdir().unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let app = crate::hub::router(
            crate::hub::Hub::new(crate::store::Store::open(&dir.path().join("hub.db")).unwrap())
                .unwrap(),
            "tok".into(),
        );
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let seed = crate::client::Client::new(&base, "tok".into(), dir.path().join("spool"));
        let actor = |id: &str, kind: crate::event::ActorKind| crate::event::Actor {
            kind,
            id: id.into(),
        };
        let (agent, lead) = (AGENT, LEAD);
        seed.write(&Envelope::new(
            actor("host:h", crate::event::ActorKind::Host),
            "p",
            Known::HostHealth(Box::new(HostHealth {
                host: "h".into(),
                disk_free: 0,
                disk_total: 0,
                agents: 0,
                machine: None,
                disk: None,
                repos: vec!["o/p".into()],
                numbers_apart: None,
                held: None,
                claude_untrusted: None,
                stats: None,
                commit: None,
                behind_since: None,
                renames: None,
                succeeds: None,
                gives: None,
                scanned_at: None,
                heavy_running: None,
                heavy: None,
                homebrew: None,
                with_cleanup: None,
                rotate_refused: None,
                programs: None,
            })),
        ))
        .await
        .unwrap();
        for a in [agent, lead] {
            seed.write(&Envelope::new(
                actor("host:h", crate::event::ActorKind::Host),
                "p",
                Known::AgentUp(AgentUp {
                    agent: a.into(),
                    host: "h".into(),
                    kind: None,
                    state: AgentState::Idle,
                    pane: None,
                }),
            ))
            .await
            .unwrap();
        }
        for n in 1..=3 {
            seed.write_exclusive(
                &Envelope::new(
                    actor(agent, crate::event::ActorKind::Agent),
                    "p",
                    Known::TaskAssigned(TaskAssigned {
                        expect: None,
                        agent: agent.into(),
                        lead: Some(lead.into()),
                    }),
                )
                .task(format!("task:p/{n}")),
            )
            .await
            .unwrap();
        }
        seed.write(
            &Envelope::new(
                actor(agent, crate::event::ActorKind::Agent),
                "p",
                Known::BlockerRaised(BlockerRaised {
                    agent: None,
                    what: "waiting on a review".into(),
                    owner: None,
                    unblocks_when: None,
                    wake_at: None,
                    pid: None,
                    started: None,
                }),
            )
            .task("task:p/1"),
        )
        .await
        .unwrap();
        let cfg = crate::host::Config {
            host: "h".into(),
            session: "s".into(),
            mux: crate::mux::Mux::herdr(dir.path().join("none.sock")),
            replica: dir.path().join("replica.db"),
            data_dir: dir.path().to_path_buf(),
            repos: vec!["o/p".into()],
            checkouts: BTreeMap::new(),
            config_dir: None,
            locks: Vec::new(),
            heavy_root: None,
            lower: false,
            stall_min: 15,
            waiting_min: 10,
            stuck_act: false,
            scratch: None,
        };
        let host = Arc::new(Host::new(
            cfg,
            crate::client::Client::new(&base, "tok".into(), dir.path().join("hspool")),
            crate::store::Store::open(&dir.path().join("replica.db")).unwrap(),
        ));
        let checkouts = BTreeMap::from([("o/p".to_string(), dir.path().to_path_buf())]);
        Ending {
            dir,
            seed,
            server,
            host,
            checkouts,
        }
    }

    impl Ending {
        /// One pass over `s`, the forge answering `nodes` for the three records.
        async fn pass(&self, s: &State, nodes: [&str; 3]) -> State {
            let gh = self.dir.path().join("gh");
            let [a, b, c] = nodes;
            crate::write_script(
                &gh,
                &format!(
                    "#!/bin/sh\nprintf '%s' '{{\"data\":{{\"repository\":{{\"r0\":{a},\"r1\":{b},\"r2\":{c}}}}}}}'\n"
                ),
            );
            let gh = gh.to_str().unwrap();
            let lately = Lately::default();
            close_ended(&self.host, s, &self.checkouts, gh, Utc::now(), &lately).await;
            self.seed.state().await.unwrap()
        }
    }

    const DONE: &str =
        r#"{"issueState":"CLOSED","stateReason":"COMPLETED","closedAt":"2026-03-02T10:00:00Z"}"#;

    /// The check end to end: three closed records give each recipient one summary.
    #[tokio::test]
    async fn phase_two_fyi_three_ended_tasks_send_one_summary_per_recipient() {
        let e = three_tasks().await;
        let s = e.seed.state().await.unwrap();
        let s = e.pass(&s, [DONE; 3]).await;
        for n in 1..=3 {
            let task = &s.tasks[&format!("task:p/{n}")];
            assert_eq!(task.state(), TaskState::Completed);
            assert_eq!(
                task.record,
                Some(TaskRecord {
                    state: RecordState::Completed,
                    at: "2026-03-02T10:00:00Z".parse().unwrap(),
                })
            );
        }
        assert!(s.blockers.is_empty(), "its open blocker resolved");
        let told: BTreeSet<&str> = s.msgs().values().map(|m| m.to.as_str()).collect();
        assert_eq!(
            told,
            BTreeSet::from([AGENT, LEAD]),
            "the owner and its lead heard the end once"
        );
        assert_eq!(s.msgs().len(), 2, "one summary per recipient");
        for m in s.msgs().values() {
            for n in 1..=3 {
                assert!(m.text.contains(&format!("task:p/{n}")), "{}", m.text);
            }
        }
        e.server.abort();
    }

    #[tokio::test]
    async fn a_record_is_written_only_for_the_link_that_was_asked_about() {
        let e = three_tasks().await;
        let mut s = e.seed.state().await.unwrap();
        // The pass saw another link on the first task than the hub has now.
        s.tasks.get_mut("task:p/1").unwrap().url = Some("https://github.com/o/p/issues/9".into());
        let open = r#"{"issueState":"OPEN","stateReason":null,"closedAt":null}"#;
        // The third is not answered for.
        let s = e.pass(&s, [DONE, open, "null"]).await;
        for n in 1..=3 {
            let task = &s.tasks[&format!("task:p/{n}")];
            assert!(!task.state().is_terminal(), "{n}");
            assert_eq!(task.record, None, "{n}");
        }
        assert_eq!(s.blockers.len(), 1);
        e.server.abort();
    }

    #[tokio::test]
    async fn a_task_its_agent_closed_gets_a_record_and_nothing_else() {
        let e = three_tasks().await;
        let s = e.seed.state().await.unwrap();
        let close = Envelope::new(
            crate::event::Actor {
                kind: crate::event::ActorKind::Agent,
                id: AGENT.into(),
            },
            "p",
            Known::TaskState(TaskStateChanged {
                state: TaskState::Canceled,
                reason: None,
            }),
        )
        .task("task:p/3")
        .re(s.tasks["task:p/3"].attempt().unwrap());
        e.seed.write_exclusive(&close).await.unwrap();
        let s = e.seed.state().await.unwrap();
        let open = r#"{"issueState":"OPEN","stateReason":null,"closedAt":null}"#;
        // The closed one is asked in the slot the two open ones leave free.
        let s = e.pass(&s, [open, open, DONE]).await;
        let task = &s.tasks["task:p/3"];
        assert_eq!(
            task.record.as_ref().map(|r| r.state),
            Some(RecordState::Completed)
        );
        assert_eq!(task.state(), TaskState::Canceled);
        assert_eq!(s.blockers.len(), 1);
        assert!(s.msgs().is_empty(), "no end to tell of");
        e.server.abort();
    }

    #[test]
    fn closed_tasks_take_their_turn() {
        let asked = |at, unread| Some(Asked { at: t(at), unread });
        let closed = vec![
            ("old", t(1), None),
            ("asked lately", t(9), asked(200, false)),
            ("new", t(5), None),
            ("asked long ago", t(2), asked(100, false)),
            ("unread", t(8), asked(100, true)),
        ];
        assert_eq!(
            in_line(closed.clone(), t(300), 9),
            ["new", "old", "asked long ago", "asked lately"]
        );
        assert_eq!(in_line(closed.clone(), t(300), 2), ["new", "old"]);
        assert_eq!(in_line(closed.clone(), t(300), 0), [""; 0]);
        let next_day = t(100) + Duration::days(1);
        assert_eq!(
            in_line(closed, next_day, 9),
            ["new", "old", "unread", "asked long ago", "asked lately"]
        );
    }

    #[test]
    fn only_a_change_of_the_record_is_written() {
        use RecordState::{Completed, NotPlanned, Open};
        let told = |state, at: Option<i64>| Told {
            state,
            at: at.map(t),
        };
        let rec = |state, at| TaskRecord { state, at: t(at) };
        let asked = t(100);
        let owed = |told, stands: Option<TaskRecord>| record_owed(told, stands.as_ref(), asked);
        assert_eq!(owed(told(Open, None), None), None, "none reads as open");
        assert_eq!(
            owed(told(Completed, Some(5)), None),
            Some(rec(Completed, 5))
        );
        assert_eq!(
            owed(told(Completed, Some(5)), Some(rec(Completed, 5))),
            None
        );
        assert_eq!(
            owed(told(Completed, Some(9)), Some(rec(Completed, 5))),
            Some(rec(Completed, 9)),
            "closed again after a reopening nobody saw"
        );
        assert_eq!(
            owed(told(NotPlanned, Some(5)), Some(rec(Completed, 5))),
            Some(rec(NotPlanned, 5))
        );
        assert_eq!(
            owed(told(Completed, Some(3)), Some(rec(Open, 5))),
            None,
            "older"
        );
        assert_eq!(
            owed(told(Open, None), Some(rec(Completed, 5))),
            Some(rec(Open, 100))
        );
        assert_eq!(owed(told(Open, None), Some(rec(Open, 5))), None);
        assert_eq!(owed(told(Completed, None), None), None, "no date to read");
    }

    #[test]
    fn phase_two_fyi_only_live_nonroot_recipients() {
        let now = t(0);
        let mut s = State::default();
        for id in ["agent:h/s/owner", "agent:h/s/lead", "agent:h/s/root"] {
            s.agents.insert(
                id.into(),
                serde_json::from_value(serde_json::json!({
                    "host": "h", "state": "idle", "since": now
                }))
                .unwrap(),
            );
        }
        s.roles.insert(
            "agent:h/s/root".into(),
            crate::state::Role {
                level: crate::event::Level::RootCoordinator,
                lead: None,
                domain: None,
                by: "host:h".into(),
                since: now,
            },
        );
        let lead = "agent:h/s/lead";
        let root = "agent:h/s/root";
        let owner = "agent:h/s/owner";
        assert_eq!(
            fyi_recipients(&s, Some("agent:h/s/gone"), Some(lead)),
            BTreeSet::from([lead.into()])
        );
        assert_eq!(
            fyi_recipients(&s, Some(owner), Some(root)),
            BTreeSet::from([owner.into()])
        );
        assert_eq!(
            fyi_recipients(&s, Some(root), Some(lead)),
            BTreeSet::from([lead.into()])
        );
    }
}
