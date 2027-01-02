//! Spawns refused for machine pressure (#374): `agent-fleet spawn` writes `spawn.queued` instead
//! of failing, and the host it ran on retries it here, oldest first, until the limits let it
//! start, its requester drops it (`agent-fleet unqueue`), or `MAX_WAIT` passes and the requester
//! is told. The decision is pure (`due`); `serve` runs it.
//!
//! One entry is one explicit state (#641): `Waiting` in the queue, `Trying` while the host's
//! retry runs — the `spawn.retry` claim is written before the child, so a restart can tell the
//! attempt from one nobody ran — and `Left` with the outcome, kept for `SPAWN_KEPT` like an
//! answered spawn. A `spawn.requested` naming the entry in `re` closes it `started`; one
//! naming an entry already `Left` is refused outright, so a drop that folded before the
//! request wins and no start is ever written twice. `Left` also tracks `told`: the requester's
//! `SPAWN-FAILED` (`msg.sent` `re` = the entry) is owed until it folds.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration as Wait;

use chrono::{DateTime, Duration, Utc};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::event::{Known, MsgSent, SpawnQueued, SpawnRetry, SpawnUnqueued, Unqueued};
use crate::host::Host;
use crate::priority::{self, Class, Rank};
use crate::state::State;

/// A `spawn.queued` and what became of it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Queued {
    pub request: SpawnQueued,
    /// Who asked (the request's actor id): the retry is written as it, and only it may drop.
    pub by: String,
    pub project: String,
    /// The `spawn.queued`'s `ts`.
    pub since: DateTime<Utc>,
    /// Where it is; absent from an older hub's state, it waited with no tries yet.
    #[serde(default)]
    pub phase: Phase,
    /// The host's `SPAWN-FAILED` naming this target but no entry (tells had no `re` before):
    /// a close that owes a tell has then had it.
    #[serde(default)]
    pub tell_sent: bool,
}

/// The one state a queued spawn moves through; every writer goes through `next`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "phase", rename_all = "snake_case")]
pub enum Phase {
    /// In the queue. `tries` counts the retries the host already began, so an attempt's
    /// `spawn.retry` that lands twice is refused.
    Waiting { tries: u32 },
    /// Attempt `attempt` is running (`spawn.retry` folded `at`): a `spawn.requested` naming
    /// the entry ends it `started`, and a stale one retries as a newer attempt.
    Trying { attempt: u32, at: DateTime<Utc> },
    /// The outcome. `spawn` is the `spawn.requested` a start wrote; `told` is whether the
    /// requester's tell folded — `started` and `dropped` are owed none.
    Left {
        outcome: Unqueued,
        /// The `spawn.requested` a `started` wrote.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        spawn: Option<String>,
        /// What the retry printed, or why it was dropped.
        #[serde(default, skip_serializing_if = "String::is_empty")]
        detail: String,
        #[serde(default)]
        told: bool,
        /// The ending event's `ts`; `Left` entries prune `SPAWN_KEPT` after it.
        at: DateTime<Utc>,
    },
}

impl Default for Phase {
    fn default() -> Self {
        Phase::Waiting { tries: 0 }
    }
}

impl Phase {
    /// Out of the queue: the entry stays as proof of the outcome, but nothing may move it.
    pub fn left(&self) -> bool {
        matches!(self, Phase::Left { .. })
    }

    /// `Waiting` or `Trying`: still the queue's business.
    pub fn open(&self) -> bool {
        !self.left()
    }
}

/// One input to the queue's transition table (`next`).
#[derive(Debug, Clone, Copy)]
pub enum Move<'a> {
    /// `spawn.retry` from the entry's host: attempt `attempt` began `at`.
    Try { attempt: u32, at: DateTime<Utc> },
    /// A `spawn.requested` naming the entry in `re`; `spawn` is the request's id (`None` for
    /// a `spawn.unqueued` `started` from before the request carried the link).
    Started {
        spawn: Option<&'a str>,
        at: DateTime<Utc>,
    },
    /// `spawn.unqueued` `dropped` — the fold already checked that only the requester wrote it.
    Dropped { detail: &'a str, at: DateTime<Utc> },
    /// `spawn.unqueued` `expired`.
    Expired { detail: &'a str, at: DateTime<Utc> },
    /// `spawn.unqueued` `failed`.
    Failed { detail: &'a str, at: DateTime<Utc> },
    /// The requester's `SPAWN-FAILED` tell folded (`msg.sent` `re` = the entry).
    Told,
}

/// The one transition table: the phase `(phase, mv)` moves to, or `None` — a refused move
/// changes nothing. No side effects: the writer acts only after this returns `Some`.
pub fn next(phase: &Phase, mv: &Move) -> Option<Phase> {
    use Move::*;
    let left =
        |outcome, spawn: Option<&str>, detail: &str, told: bool, at: DateTime<Utc>| Phase::Left {
            outcome,
            spawn: spawn.map(str::to_string),
            detail: detail.to_string(),
            told,
            at,
        };
    match (phase, mv) {
        // A retry is a newer attempt than anything begun so far: `Waiting` keeps the last
        // attempt in `tries`, `Trying` in `attempt`; only a bigger number moves either.
        (Phase::Waiting { tries }, Try { attempt, at }) if attempt > tries => Some(Phase::Trying {
            attempt: *attempt,
            at: *at,
        }),
        (
            Phase::Trying {
                attempt: current, ..
            },
            Try { attempt, at },
        ) if attempt > current => Some(Phase::Trying {
            attempt: *attempt,
            at: *at,
        }),
        // `started` naming a request is that request folding. Without one it is a host's
        // `spawn.unqueued`: it closes only an entry nothing claimed (a host older than
        // `spawn.retry`); after a claim the request alone says it started, as the retry's
        // child can exit 0 with its request still spooled.
        (
            Phase::Waiting { .. } | Phase::Trying { .. },
            Started {
                spawn: Some(id),
                at,
            },
        ) => Some(left(Unqueued::Started, Some(id), "", true, *at)),
        (Phase::Waiting { tries: 0 }, Started { spawn: None, at }) => {
            Some(left(Unqueued::Started, None, "", true, *at))
        }
        // A drop lands while a retry runs: it wins unless the request folded first — refusing
        // the request below is what keeps a dropped spawn from starting.
        (Phase::Waiting { .. } | Phase::Trying { .. }, Dropped { detail, at }) => {
            Some(left(Unqueued::Dropped, None, detail, true, *at))
        }
        (Phase::Waiting { .. } | Phase::Trying { .. }, Expired { detail, at }) => {
            Some(left(Unqueued::Expired, None, detail, false, *at))
        }
        (Phase::Waiting { .. } | Phase::Trying { .. }, Failed { detail, at }) => {
            Some(left(Unqueued::Failed, None, detail, false, *at))
        }
        (
            Phase::Left {
                outcome,
                spawn,
                detail,
                told: false,
                at,
            },
            Told,
        ) => Some(Phase::Left {
            outcome: *outcome,
            spawn: spawn.clone(),
            detail: detail.clone(),
            told: true,
            at: *at,
        }),
        _ => None,
    }
}

/// A queued spawn that still cannot start after this is reported to its requester and leaves
/// the queue.
pub const MAX_WAIT: Duration = Duration::hours(2);

/// How often the host retries its queue.
const EVERY: Duration = Duration::minutes(2);

/// [`EVERY`], or the shorter interval a test sets, so that it need not sit through one.
fn every() -> Duration {
    let set = std::env::var("AGENT_FLEET_TEST_QUEUE_S").ok();
    let set = set.and_then(|s| s.parse().ok());
    set.map_or(EVERY, Duration::seconds)
}

/// A `Trying` this old has lost its child (the 60 s limit kills its group, and any
/// `spawn.requested` it wrote would have folded): the pass retries it as a newer attempt.
const TRY_STALE: Duration = Duration::seconds(90);

/// [`TRY_STALE`], and never more than the interval of the passes: a retry that the limits
/// refused stays `Trying`, and the next pass takes it, also with the shorter one of a test.
/// A second under it: the claim is written a moment after its pass began.
fn stale_after(every: Duration) -> Duration {
    TRY_STALE.min(every - Duration::seconds(1))
}

/// `agent-fleet spawn --no-queue`'s exit status for a refusal over the limits (EX_TEMPFAIL):
/// the retry keeps the entry queued.
pub const EXIT_OVER_LIMITS: i32 = 75;

/// The status of a retry whose target host cannot start an agent (`spawn::CannotStart`,
/// EX_UNAVAILABLE): the entry stays queued, and younger ones, maybe for other hosts, are tried.
pub const EXIT_CANNOT_START: i32 = 69;

/// The status of a `--reviews` retry whose review somebody already has (#2830): the entry leaves
/// the queue as `failed`, and its tell says who, not that something failed.
pub const EXIT_NOT_NEEDED: i32 = 80;

#[derive(Debug, PartialEq)]
pub enum Step {
    /// `Left` with the requester untold: the `SPAWN-FAILED` tell is owed.
    Tell(String),
    /// Waited past `MAX_WAIT`: `spawn.unqueued` `expired`, then the tell.
    Expire(String),
    /// Run the retry as attempt `attempt` (`spawn.retry` first, then the child).
    Try { id: String, attempt: u32 },
}

/// The queued spawns of `host` in the one order (`priority`): a reviewer's first, then the
/// place of the issue's task in the order of goals, then age.
pub(crate) fn ordered<'a>(
    s: &'a State,
    host: &str,
    now: DateTime<Utc>,
) -> Vec<(&'a String, &'a Queued)> {
    let places = priority::places(s);
    let key = |q: &Queued| {
        let target = q.request.target.as_str();
        let (repo, issue) = target.rsplit_once('#').unwrap_or((target, ""));
        let task = (issue.parse().ok()).map(|n| crate::state::task_id(repo, n));
        let args = &q.request.args;
        // `--reviews` needs no `--profile` (#2823): the documented form of a review.
        let reviewer = args
            .iter()
            .any(|a| a == "--profile=reviewer" || a == "--reviews" || a.starts_with("--reviews="))
            || args.windows(2).any(|w| w == ["--profile", "reviewer"]);
        let rank = Rank {
            class: match reviewer {
                true => Class::Review,
                false => Class::Work,
            },
            place: priority::place_of(
                s,
                &places,
                task.as_deref().unwrap_or_default(),
                crate::state::task_project(repo),
            ),
        };
        priority::key(rank, q.since.timestamp(), now.timestamp())
    };
    let mut q: Vec<(&String, &Queued)> = s
        .queued
        .iter()
        .filter(|(_, q)| q.request.host == host)
        .collect();
    q.sort_by_cached_key(|(id, q)| (key(q), q.since, id.as_str()));
    q
}

/// What `host` does with its queue now, in the one order.
pub fn due(s: &State, host: &str, now: DateTime<Utc>) -> Vec<Step> {
    let mut out = Vec::new();
    for (id, q) in ordered(s, host, now) {
        match &q.phase {
            Phase::Left { told: false, .. } => out.push(Step::Tell(id.clone())),
            Phase::Left { .. } => {}
            // A paused goal's entry does not expire: its retry is refused, and it waits (#3035).
            _ if (s.queue_clock(&q.by, &q.request.args, q.since))
                .is_some_and(|from| now - from > MAX_WAIT) =>
            {
                out.push(Step::Expire(id.clone()))
            }
            Phase::Waiting { tries } => out.push(Step::Try {
                id: id.clone(),
                attempt: tries + 1,
            }),
            Phase::Trying { attempt, at } if now - *at > stale_after(every()) => {
                out.push(Step::Try {
                    id: id.clone(),
                    attempt: attempt + 1,
                })
            }
            Phase::Trying { .. } => {}
        }
    }
    out
}

/// The 1-based place of the queued spawn `id` in its host's queue.
pub fn place(s: &State, id: &str, now: DateTime<Utc>) -> Option<usize> {
    let host = &s.queued.get(id)?.request.host;
    ordered(s, host, now)
        .into_iter()
        .filter(|(_, q)| q.phase.open())
        .position(|(i, _)| i == id)
        .map(|p| p + 1)
}

/// The command line a queued spawn keeps, from the arguments after the program: without what
/// the retry sets itself (`--as`, `--no-wait`, `--no-queue`, `--queued`), and with `--instance`
/// and `--project` pinned when they came from the environment, which the host does not share.
pub fn kept_args(
    raw: impl IntoIterator<Item = String>,
    instance: &str,
    project: &str,
) -> Vec<String> {
    let mut out = Vec::new();
    let mut raw = raw.into_iter();
    while let Some(a) = raw.next() {
        match a.as_str() {
            "--no-wait" | "--no-queue" => {}
            "--as" | "--queued" => {
                raw.next();
            }
            _ if a.starts_with("--as=") || a.starts_with("--queued=") => {}
            _ => out.push(a),
        }
    }
    let given = |flag: &str| {
        out.iter()
            .any(|a| a == flag || a.starts_with(&format!("{flag}=")))
    };
    let mut pin = Vec::new();
    if !given("--instance") {
        pin.extend(["--instance".to_string(), instance.to_string()]);
    }
    if !given("--project") {
        pin.extend(["--project".to_string(), project.to_string()]);
    }
    pin.extend(out);
    pin
}

/// Why a spawn refused for the limits is not queued (`Err`), or the queued spawn it repeats
/// (`Ok(Some(id))`), or `Ok(None)`: queue it. Only a host that is up retries its queue. Work with
/// no issue is queued too (#423): the host assigns its task (#376), and the retry re-runs the
/// `--title`. An entry that `Left` blocks nothing: its outcome is history. A repeat matches on the
/// target alone, whatever host holds the entry: two hosts must not each queue and start one issue
/// (#664). Work with no issue has the repo as target, which names no one piece of work: a repeat
/// there is the same target with the same `args` (the same `--title`).
pub fn admit(
    s: &State,
    host: &str,
    target: &str,
    args: &[String],
    has_issue: bool,
    now: DateTime<Utc>,
) -> Result<Option<String>, String> {
    let up = |h: &str| {
        s.hosts
            .get(h)
            .is_some_and(|h| now - h.ts <= Duration::minutes(3))
    };
    if !up(host) {
        return Err(format!("no `agent-fleet host` up on {host} to retry it"));
    }
    Ok(s.queued
        .iter()
        .find(|(_, q)| {
            q.request.target == target
                && (has_issue || q.request.args == args)
                && q.phase.open()
                && (q.request.host == host || up(&q.request.host))
        })
        .map(|(id, _)| id.clone()))
}

/// Whether a queued entry is the shape `kept_args` writes: only `--instance`/`--project` with
/// values before the subcommand, the subcommand `spawn`, its target the entry's, no `--as` after.
/// The entry comes from the hub, and the host runs it as itself: anything else is never run.
pub fn shape(q: &Queued) -> Result<(), String> {
    let bad = |why: &str| Err(format!("not a queued spawn ({why}): {:?}", q.request.args));
    let mut a = q.request.args.iter();
    let sub = loop {
        let Some(w) = a.next() else {
            return bad("no subcommand");
        };
        match w.as_str() {
            "--instance" | "--project" => match a.next() {
                Some(v) if !v.is_empty() && !v.starts_with('-') && v != "spawn" => {}
                _ => return bad("flag without a value"),
            },
            _ if (w.starts_with("--instance=") || w.starts_with("--project="))
                && !w.ends_with('=') => {}
            _ => break w,
        }
    };
    if sub != "spawn" {
        return bad("subcommand is not spawn");
    }
    if a.next() != Some(&q.request.target) {
        return bad("target is not the entry's");
    }
    if a.any(|w| {
        w == "--as" || w.starts_with("--as=") || w == "--queued" || w.starts_with("--queued=")
    }) {
        return bad("--as/--queued");
    }
    Ok(())
}

/// The arguments of the retry: the same spawn, written as its requester, never queued again;
/// `--queued` is what links its `spawn.requested` back to the entry (`re`).
pub(crate) fn retry_args(id: &str, q: &Queued) -> Vec<String> {
    let mut a = vec!["--as".into(), q.by.clone()];
    a.extend(q.request.args.iter().cloned());
    a.extend([
        "--no-queue".into(),
        "--no-wait".into(),
        "--queued".into(),
        id.to_string(),
    ]);
    a
}

/// What the host's queue pass has seen: when it last ran.
#[derive(Default)]
pub struct Seen {
    /// Why each entry's last retry could not start there, for the tell that drops it.
    waits: BTreeMap<String, String>,
    last: Option<DateTime<Utc>>,
}

impl Seen {
    /// Keeps why entry `id` was refused over the limits just now; whether that is another reason
    /// than the one before, and so worth a line in the log.
    fn over_limits(&mut self, id: &str, why: String) -> bool {
        let new = gist(&why);
        let old = self.waits.insert(id.to_string(), why);
        old.is_none_or(|old| gist(&old) != new)
    }
}

/// A refusal without what moves from pass to pass: its numbers, and the list of what is largest.
fn gist(why: &str) -> String {
    let why = why.split("; largest: ").next().unwrap_or(why);
    let moves = |c: char| c.is_ascii_digit() || c == '.';
    why.chars().filter(|c| !moves(*c)).collect()
}

/// A `spawn.unqueued` closing the entry. Whether it did is the fold's call.
async fn unqueue(host: &Host, id: &str, outcome: Unqueued, detail: String) {
    let e = host
        .presence(Known::SpawnUnqueued(SpawnUnqueued { outcome, detail }))
        .re(id);
    if !host.publish(e).await {
        eprintln!("agent-fleet host: queued spawn {id}: {outcome:?} was not written");
    }
}

/// The requester's `SPAWN-FAILED`, `re` = the entry: its own fold is what marks `Left` `told`,
/// so one the log dropped is re-sent by a later pass.
async fn tell(host: &Host, s: &State, id: &str, q: &Queued, text: String) -> bool {
    let to = s.outcome_recipient(&q.by);
    let e = host
        .presence(Known::MsgSent(MsgSent {
            to,
            kind: "SPAWN-FAILED".into(),
            reference: q.request.target.clone(),
            text,
            closes: Vec::new(),
            group: None,
            answer_by: None,
        }))
        .re(id);
    host.publish(e).await
}

/// One pass: tells owed first, then expire what waited too long, then retry the rest oldest
/// first. It stops trying at the first start, so the next sees the load that one adds, and at
/// the first refusal for the limits, so nothing younger jumps the queue.
pub async fn serve(host: &Arc<Host>, s: &State, seen: &mut Seen) {
    match crate::cmdline::this_exe() {
        Ok(exe) => serve_with(host, s, seen, &exe).await,
        Err(e) => eprintln!("agent-fleet host: queued spawn: no own binary: {e}"),
    }
}

/// The ranks this machine's heavy queue orders by, as the state holds them now.
fn keep_ranks(host: &Host, s: &State) {
    let Some(root) = &host.cfg.heavy_root else {
        return;
    };
    // The default instance's data dir is the root itself; a named one's is named after it.
    let instance = match host.cfg.data_dir == *root {
        true => None,
        false => host.cfg.data_dir.file_name().and_then(|n| n.to_str()),
    };
    let instance = instance.unwrap_or(crate::client::DEFAULT_INSTANCE);
    if let Err(e) = priority::store(root, instance, &priority::ranks(s, &host.cfg.host)) {
        eprintln!("agent-fleet host: the queue's ranks were not kept: {e:#}");
    }
}

pub(crate) async fn serve_with(host: &Arc<Host>, s: &State, seen: &mut Seen, exe: &Path) {
    let now = Utc::now();
    if seen.last.is_some_and(|t| now - t < every()) {
        return;
    }
    seen.last = Some(now);
    let open = |id: &String| s.queued.get(id).is_some_and(|q| q.phase.open());
    seen.waits.retain(|id, _| open(id));
    keep_ranks(host, s);
    let mut done = false;
    for step in due(s, &host.cfg.host, now) {
        match step {
            Step::Tell(id) => {
                if let Some(Queued {
                    phase: Phase::Left { detail, .. },
                    ..
                }) = s.queued.get(&id)
                {
                    tell(host, s, &id, &s.queued[&id], detail.clone()).await;
                }
            }
            Step::Expire(id) => {
                let q = &s.queued[&id];
                let text = format!(
                    "spawn of {} queued {} min ago still cannot start: {}; dropped from the queue — spawn it again when the host has room",
                    q.request.target,
                    (now - q.since).num_minutes(),
                    seen.waits.get(&id).unwrap_or(&q.request.reason)
                );
                // Only the close: the tell is owed by the folded `Left`, so a close the fold
                // refused (a drop or a start got there first) tells nobody anything.
                unqueue(host, &id, Unqueued::Expired, text).await;
            }
            Step::Try { .. } if done => {}
            Step::Try { id, attempt } => {
                let q = &s.queued[&id];
                // The claim folds ahead of the child it covers: a host that stops here leaves
                // the attempt `Trying`, never a retry nobody wrote down.
                let claim = host
                    .presence(Known::SpawnRetry(SpawnRetry { attempt }))
                    .re(&id);
                if !host.publish(claim).await {
                    eprintln!(
                        "agent-fleet host: queued spawn {id}: attempt {attempt} was not written"
                    );
                    continue;
                }
                let checked = shape(q).and_then(|()| {
                    if Path::new(&q.request.dir).is_dir() {
                        Ok(())
                    } else {
                        Err(format!("no directory {:?} to run it in", q.request.dir))
                    }
                });
                if let Err(why) = checked {
                    let text = format!("queued spawn of {} not run: {why}", q.request.target);
                    unqueue(host, &id, Unqueued::Failed, text).await;
                    continue;
                }
                let mut c = tokio::process::Command::new(exe);
                c.args(retry_args(&id, q))
                    .current_dir(&q.request.dir)
                    .env("HERDR_SESSION", &host.cfg.session);
                match crate::kill::limited(c, Wait::from_secs(60)).await {
                    Ok(o) if o.status.success() => {
                        done = true;
                        eprintln!(
                            "agent-fleet host: queued spawn {} requested",
                            q.request.target
                        );
                        // For a hub or CLI that drops an entry only on `spawn.unqueued`: this
                        // fold ignores it, the child's `spawn.requested` (`re`) closes it.
                        unqueue(host, &id, Unqueued::Started, String::new()).await;
                    }
                    // The entry shows its first refusal for good; this one is said here (#3033).
                    Ok(o) if o.status.code() == Some(EXIT_OVER_LIMITS) => {
                        done = true;
                        let said = String::from_utf8_lossy(&o.stderr);
                        // The refusal is the last line; notes on the config may stand before it.
                        let why = said.trim().lines().last().unwrap_or_default();
                        let why = why.strip_prefix("agent-fleet: ").unwrap_or(why).to_string();
                        if !why.is_empty() && seen.over_limits(&id, why.clone()) {
                            eprintln!("agent-fleet host: queued spawn {}: {why}", q.request.target);
                        }
                    }
                    Ok(o) if o.status.code() == Some(EXIT_CANNOT_START) => {
                        let why = String::from_utf8_lossy(&o.stderr).trim().to_string();
                        eprintln!("agent-fleet host: queued spawn {}: {why}", q.request.target);
                        seen.waits.insert(id, why);
                    }
                    Ok(o) if o.status.code() == Some(EXIT_NOT_NEEDED) => {
                        let said = String::from_utf8_lossy(&o.stderr);
                        // As above: notes may stand before it.
                        let why = said.trim().lines().last().unwrap_or_default();
                        let text = format!("queued spawn of {} {why}", q.request.target);
                        eprintln!("agent-fleet host: {text}");
                        unqueue(host, &id, Unqueued::Failed, text).await;
                    }
                    // Not run, or cut off at the timeout (it may have written its request):
                    // `Trying` goes stale and the next pass retries it as a newer attempt;
                    // `MAX_WAIT` still bounds it.
                    Err(e) => {
                        done = true;
                        eprintln!(
                            "agent-fleet host: queued spawn {}: {e:#}; retry next pass",
                            q.request.target
                        );
                    }
                    Ok(o) => {
                        let why = String::from_utf8_lossy(&o.stderr).trim().to_string();
                        let text = format!("queued spawn of {} failed: {why}", q.request.target);
                        unqueue(host, &id, Unqueued::Failed, text).await;
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::event::SpawnQueued;

    fn queued(host: &str, by: &str, mins_ago: i64, now: DateTime<Utc>) -> Queued {
        Queued {
            request: SpawnQueued {
                target: "o/r#1".into(),
                args: ["spawn", "o/r#1", "--scope", "docs only"]
                    .map(String::from)
                    .into(),
                host: host.into(),
                dir: "/w".into(),
                reason: "load".into(),
            },
            by: by.into(),
            project: "r".into(),
            since: now - Duration::minutes(mins_ago),
            phase: Phase::Waiting { tries: 0 },
            tell_sent: false,
        }
    }

    #[test]
    fn a_refusal_is_new_when_more_than_its_numbers_changed() {
        let kept = |free, name| {
            format!(
                "disk free {free} GB, 5.0 GB of it kept for 1 just started ({name} since 13:02 UTC)"
            )
        };
        let mut seen = Seen::default();
        assert!(seen.over_limits("Q1", kept("10.7", "a")), "the first");
        assert!(!seen.over_limits("Q1", kept("9.8", "a")));
        assert!(seen.over_limits("Q1", kept("9.8", "b")), "another spawn");
        let full = |free, top| format!("disk free {free} GB < 5.0 GB; largest: {top}");
        assert!(seen.over_limits("Q1", full("2.0", "/a 8.0 GB, /b 7.9 GB")));
        assert!(!seen.over_limits("Q1", full("1.9", "/b 8.1 GB, /a 8.0 GB")));
        assert_eq!(seen.waits["Q1"], full("1.9", "/b 8.1 GB, /a 8.0 GB"));
    }

    /// #3033: queued for room kept for others, then refused for a disk that is really full: the
    /// tell that drops it says the second.
    #[tokio::test]
    async fn an_expired_spawn_is_told_the_latest_refusal() {
        use crate::spawn::tests::{checkout, run};
        let dir = tempfile::tempdir().unwrap();
        let _co = checkout(dir.path());
        let (host, _stub) = run(dir.path(), &[]).await;
        let exe = dir.path().join("fleet");
        crate::write_script(
            &exe,
            "#!/bin/sh\necho 'agent-fleet: a note' >&2\necho 'agent-fleet: disk free 2.0 GB' >&2\nexit 75\n",
        );
        let now = Utc::now();
        let mut s = State::default();
        let mut q = queued(&host.cfg.host, "agent:h/s/me", 60, now);
        q.request.dir = dir.path().display().to_string();
        q.request.reason = "kept for 2 just started".into();
        s.queued.insert("Q1".into(), q);
        let mut seen = Seen::default();
        serve_with(&host, &s, &mut seen, &exe).await;
        seen.last = None;
        s.queued.get_mut("Q1").unwrap().since = now - MAX_WAIT - Duration::minutes(1);
        serve_with(&host, &s, &mut seen, &exe).await;
        let events = host.replica.lock().unwrap().all().unwrap().to_vec();
        let told = events.iter().find_map(|e| match &e.body {
            crate::event::Body::Known(Known::SpawnUnqueued(u)) => Some(u.detail.clone()),
            _ => None,
        });
        let told = told.expect("it left the queue");
        assert!(told.contains("cannot start: disk free 2.0 GB;"), "{told}");
        assert!(!told.contains("kept for"), "{told}");
    }

    /// #2830: a review somebody already has: the entry leaves, and its lead reads who has it.
    #[tokio::test]
    async fn a_retry_that_is_not_needed_leaves_the_queue_and_is_not_called_failed() {
        use crate::spawn::tests::{checkout, run};
        let dir = tempfile::tempdir().unwrap();
        let _co = checkout(dir.path());
        let (host, _stub) = run(dir.path(), &[]).await;
        let exe = dir.path().join("fleet");
        crate::write_script(
            &exe,
            "#!/bin/sh\necho 'agent-fleet: a note' >&2\necho 'not started: rv already reviews o/r#7' >&2\nexit 80\n",
        );
        let mut s = State::default();
        let mut q = queued(&host.cfg.host, "agent:h/s/me", 1, Utc::now());
        q.request.dir = dir.path().display().to_string();
        s.queued.insert("Q1".into(), q);
        serve_with(&host, &s, &mut Seen::default(), &exe).await;
        let events = host.replica.lock().unwrap().all().unwrap().to_vec();
        let left = events.iter().find_map(|e| match &e.body {
            crate::event::Body::Known(Known::SpawnUnqueued(u)) => Some(u.clone()),
            _ => None,
        });
        let left = left.expect("it left the queue");
        assert_eq!(left.outcome, Unqueued::Failed);
        assert_eq!(
            left.detail,
            "queued spawn of o/r#1 not started: rv already reviews o/r#7"
        );
    }

    #[test]
    fn a_try_is_stale_after_90_s_where_a_pass_is_2_min_apart() {
        assert_eq!(stale_after(EVERY), Duration::seconds(90));
    }

    #[test]
    fn a_try_is_stale_at_the_next_pass_where_passes_are_closer() {
        assert_eq!(stale_after(Duration::seconds(3)), Duration::seconds(2));
    }

    /// Every (phase, move) pair next to the moves it makes: a move added to `next` by
    /// accident fails here, and so does a legal move removed.
    #[test]
    fn a_queued_spawn_is_one_explicit_state_machine() {
        let t0 = "2026-12-14T00:00:00Z".parse::<DateTime<Utc>>().unwrap();
        let t1 = t0 + Duration::minutes(1);
        let waiting = |tries| Phase::Waiting { tries };
        // An input phase's `at` never decides the move; an expected one carries the move's.
        let trying = |attempt| Phase::Trying { attempt, at: t0 };
        let tried = |attempt| Phase::Trying { attempt, at: t1 };
        let left = |outcome, spawn: Option<&str>, detail: &str, told| Phase::Left {
            outcome,
            spawn: spawn.map(str::to_string),
            detail: detail.into(),
            told,
            at: t1,
        };
        let try_ = |attempt| Move::Try { attempt, at: t1 };
        let started = Move::Started {
            spawn: Some("01REQ"),
            at: t1,
        };
        let cases: Vec<(Phase, Move, Option<Phase>)> = vec![
            // Waiting accepts only a newer attempt.
            (waiting(0), try_(1), Some(tried(1))),
            (waiting(0), try_(0), None),
            (waiting(2), try_(2), None),
            (waiting(2), try_(1), None),
            (waiting(2), try_(3), Some(tried(3))),
            // A stale attempt retries as a newer one; an equal or older claim is refused.
            (trying(1), try_(2), Some(tried(2))),
            (trying(2), try_(2), None),
            (trying(2), try_(1), None),
            // Left retries never: the outcome is the proof.
            (left(Unqueued::Started, None, "", true), try_(3), None),
            (left(Unqueued::Dropped, None, "", true), try_(3), None),
            (left(Unqueued::Expired, None, "", true), try_(3), None),
            (left(Unqueued::Failed, None, "", false), try_(3), None),
            // A request naming the entry starts it, from Waiting or Trying; the fold's
            // `re` link is what makes the second write un-losable.
            (
                waiting(0),
                Move::Started {
                    spawn: Some("01REQ"),
                    at: t1,
                },
                Some(left(Unqueued::Started, Some("01REQ"), "", true)),
            ),
            (
                trying(1),
                started,
                Some(left(Unqueued::Started, Some("01REQ"), "", true)),
            ),
            (
                left(Unqueued::Started, None, "", true),
                started,
                None,
                // a second start is refused
            ),
            (left(Unqueued::Dropped, None, "", true), started, None),
            (left(Unqueued::Expired, None, "", false), started, None),
            // `spawn.unqueued` alone never closes a claimed entry.
            (
                waiting(0),
                Move::Started {
                    spawn: None,
                    at: t1,
                },
                Some(left(Unqueued::Started, None, "", true)),
            ),
            (
                trying(1),
                Move::Started {
                    spawn: None,
                    at: t1,
                },
                None,
            ),
            (
                waiting(1),
                Move::Started {
                    spawn: None,
                    at: t1,
                },
                None,
            ),
            // A drop wins while Waiting or Trying — unless the request folded first.
            (
                waiting(0),
                Move::Dropped {
                    detail: "by me",
                    at: t1,
                },
                Some(left(Unqueued::Dropped, None, "by me", true)),
            ),
            (
                trying(1),
                Move::Dropped {
                    detail: "by me",
                    at: t1,
                },
                Some(left(Unqueued::Dropped, None, "by me", true)),
            ),
            (
                left(Unqueued::Started, Some("01REQ"), "", true),
                Move::Dropped {
                    detail: "late",
                    at: t1,
                },
                None,
            ),
            // Expired and failed leave the entry owed a tell.
            (
                waiting(0),
                Move::Expired {
                    detail: "2h",
                    at: t1,
                },
                Some(left(Unqueued::Expired, None, "2h", false)),
            ),
            (
                trying(1),
                Move::Failed {
                    detail: "nope",
                    at: t1,
                },
                Some(left(Unqueued::Failed, None, "nope", false)),
            ),
            (
                left(Unqueued::Started, None, "", true),
                Move::Expired {
                    detail: "late",
                    at: t1,
                },
                None,
            ),
            // The tell marks `told`, once.
            (
                left(Unqueued::Expired, None, "2h", false),
                Move::Told,
                Some(left(Unqueued::Expired, None, "2h", true)),
            ),
            (left(Unqueued::Expired, None, "2h", true), Move::Told, None),
            (waiting(0), Move::Told, None),
            (trying(1), Move::Told, None),
        ];
        for (phase, mv, want) in cases {
            assert_eq!(next(&phase, &mv), want, "{phase:?} + {mv:?}");
        }
    }

    #[test]
    fn a_queued_spawn_outcome_never_rings_an_unmanaged_pane() {
        let mut s = State::default();
        let q = queued("box", "agent:box/s/me", 1, Utc::now());
        // Not up at all: the tell still waits for it, as before.
        assert_eq!(s.outcome_recipient(&q.by), "agent:box/s/me");
        // Up but outside the fleet tree (no spawn record, no role): the coordinator hears.
        s.agents.insert(
            "agent:box/s/me".into(),
            crate::state::Agent {
                bg_job: false,
                life: String::new(),
                host: "box".into(),
                kind: None,
                pane: None,
                state: crate::event::AgentState::Idle,
                since: Utc::now(),
                worked: None,
                finished: None,
                session: String::new(),
                usage: None,
            },
        );
        assert_eq!(s.outcome_recipient(&q.by), crate::event::COORDINATOR);
        // A role alone does not save it: the chain must reach the root.
        s.roles.insert(
            "agent:box/s/me".into(),
            crate::state::Role {
                level: crate::event::Level::Implementer,
                lead: None,
                domain: None,
                by: "x".into(),
                since: Utc::now(),
            },
        );
        assert_eq!(s.outcome_recipient(&q.by), crate::event::COORDINATOR);
        s.roles.insert(
            "agent:box/s/root".into(),
            crate::state::Role {
                level: crate::event::Level::RootCoordinator,
                lead: None,
                domain: None,
                by: "x".into(),
                since: Utc::now(),
            },
        );
        s.roles.get_mut("agent:box/s/me").unwrap().lead = Some("agent:box/s/root".into());
        assert_eq!(s.outcome_recipient(&q.by), "agent:box/s/me");
    }

    #[test]
    fn a_reviewer_is_retried_before_older_work_until_the_work_has_waited_long() {
        let now = Utc::now();
        let mut s = State::default();
        s.queued
            .insert("work".into(), queued("box", "agent:box/s/l", 20, now));
        let mut review = queued("box", "agent:box/s/l", 1, now);
        review.request.args.push("--profile=reviewer".into());
        s.queued.insert("review".into(), review);
        assert_eq!(place(&s, "review", now), Some(1));
        let later = now + Duration::minutes(10);
        assert_eq!(place(&s, "review", later), Some(2));
    }

    /// `spawn <repo> --reviews <pr>` names no profile, and is a review all the same (#2823).
    #[test]
    fn a_review_asked_with_reviews_and_no_profile_goes_first_too() {
        let now = Utc::now();
        for form in [&["--reviews", "o/r#2"][..], &["--reviews=o/r#2"]] {
            let mut s = State::default();
            s.queued
                .insert("work".into(), queued("box", "agent:box/s/l", 20, now));
            let mut review = queued("box", "agent:box/s/l", 1, now);
            review
                .request
                .args
                .extend(form.iter().map(|a| a.to_string()));
            s.queued.insert("review".into(), review);
            assert_eq!(place(&s, "review", now), Some(1), "{form:?}");
        }
    }

    #[test]
    fn a_host_retries_its_own_queue_oldest_first_and_expires_what_waited_too_long() {
        let now = Utc::now();
        let mut s = State::default();
        s.queued
            .insert("b".into(), queued("box", "agent:box/s/l", 10, now));
        s.queued
            .insert("a".into(), queued("box", "agent:box/s/l", 5, now));
        s.queued
            .insert("c".into(), queued("box", "agent:box/s/l", 121, now));
        s.queued
            .insert("x".into(), queued("other", "agent:box/s/l", 200, now));
        assert_eq!(
            due(&s, "box", now),
            [
                Step::Expire("c".into()),
                Step::Try {
                    id: "b".into(),
                    attempt: 1
                },
                Step::Try {
                    id: "a".into(),
                    attempt: 1
                }
            ]
        );
        assert_eq!(place(&s, "a", now), Some(3));
        assert_eq!(place(&s, "x", now), Some(1));
        assert_eq!(place(&s, "gone", now), None);
    }

    #[test]
    fn a_pass_owes_an_untold_close_and_retries_only_a_stale_attempt() {
        let now = Utc::now();
        let mut s = State::default();
        let mut failed = queued("box", "agent:box/s/l", 30, now);
        failed.phase = Phase::Left {
            outcome: Unqueued::Failed,
            spawn: None,
            detail: "queued spawn of o/r#1 failed: nope".into(),
            told: false,
            at: now - Duration::minutes(5),
        };
        s.queued.insert("f".into(), failed);
        let mut told = queued("box", "agent:box/s/l", 40, now);
        told.phase = Phase::Left {
            outcome: Unqueued::Expired,
            spawn: None,
            detail: "queued 40 min".into(),
            told: true,
            at: now - Duration::minutes(10),
        };
        s.queued.insert("done".into(), told);
        let mut running = queued("box", "agent:box/s/l", 20, now);
        running.phase = Phase::Trying {
            attempt: 1,
            at: now - Duration::seconds(10),
        };
        s.queued.insert("r".into(), running);
        let mut stale = queued("box", "agent:box/s/l", 15, now);
        stale.phase = Phase::Trying {
            attempt: 2,
            at: now - Duration::seconds(95),
        };
        s.queued.insert("t".into(), stale);
        let mut retried = queued("box", "agent:box/s/l", 3, now);
        retried.phase = Phase::Waiting { tries: 2 };
        s.queued.insert("w".into(), retried);
        assert_eq!(
            due(&s, "box", now),
            [
                Step::Tell("f".into()),
                Step::Try {
                    id: "t".into(),
                    attempt: 3
                },
                Step::Try {
                    id: "w".into(),
                    attempt: 3
                },
            ]
        );
        // A `Left` entry no longer takes a queue place.
        assert_eq!(place(&s, "f", now), None);
        assert_eq!(place(&s, "w", now), Some(3));
    }

    #[test]
    fn an_entry_that_left_no_longer_blocks_the_same_target_queueing() {
        let now = Utc::now();
        let mut s = State::default();
        s.hosts.insert(
            "box".into(),
            crate::state::Host {
                session: String::new(),
                with_cleanup: Vec::new(),
                rotate_refused: Vec::new(),
                disk_free: 1,
                disk_total: 2,
                agents: 0,
                machine: None,
                disk: None,
                repos: Vec::new(),
                mux_down: None,
                away: None,
                no_check: None,
                claude_untrusted: None,
                commit: None,
                behind_since: None,
                held: None,
                renames: false,
                succeeds: false,
                gives: false,
                scanned_at: None,
                heavy_running: None,
                heavy: None,
                homebrew: false,
                ts: now,
                started: None,
                programs: Vec::new(),
            },
        );
        let mut failed = queued("box", "agent:box/s/l", 1, now);
        failed.phase = Phase::Left {
            outcome: Unqueued::Failed,
            spawn: None,
            detail: String::new(),
            told: true,
            at: now,
        };
        s.queued.insert("q1".into(), failed);
        assert_eq!(admit(&s, "box", "o/r#1", &[], true, now), Ok(None));
        s.queued
            .insert("q2".into(), queued("box", "agent:box/s/l", 1, now));
        assert_eq!(
            admit(&s, "box", "o/r#1", &[], true, now),
            Ok(Some("q2".into()))
        );
    }

    #[test]
    fn a_queued_spawn_keeps_its_arguments_but_not_the_ones_the_retry_sets() {
        let raw = [
            "spawn",
            "o/r#1",
            "--as",
            "agent:h/s/l",
            "--no-wait",
            "--scope",
            "docs",
            "--as=x",
            "--no-queue",
            "--queued",
            "01Q",
            "--queued=01Q",
        ];
        assert_eq!(
            kept_args(raw.map(String::from), "side", "p"),
            [
                "--instance",
                "side",
                "--project",
                "p",
                "spawn",
                "o/r#1",
                "--scope",
                "docs"
            ]
        );
        // Flags given on the command line stay where they were, once.
        let raw = ["--instance=x", "--project", "q", "spawn", "o/r#1"];
        assert_eq!(kept_args(raw.map(String::from), "x", "q"), raw);
    }

    #[test]
    fn only_an_up_host_queues_and_a_repeat_names_the_spawn_already_queued() {
        let now = Utc::now();
        let mut s = State::default();
        let e = admit(&s, "box", "o/r#1", &[], true, now).unwrap_err();
        assert!(e.contains("no `agent-fleet host` up on box"), "{e}");
        s.hosts.insert(
            "box".into(),
            crate::state::Host {
                session: String::new(),
                with_cleanup: Vec::new(),
                rotate_refused: Vec::new(),
                disk_free: 1,
                disk_total: 2,
                agents: 0,
                machine: None,
                disk: None,
                repos: Vec::new(),
                mux_down: None,
                away: None,
                no_check: None,
                claude_untrusted: None,
                commit: None,
                behind_since: None,
                held: None,
                renames: false,
                succeeds: false,
                gives: false,
                scanned_at: None,
                heavy_running: None,
                heavy: None,
                homebrew: false,
                ts: now - Duration::minutes(5),
                started: None,
                programs: Vec::new(),
            },
        );
        assert!(
            admit(&s, "box", "o/r#1", &[], true, now).is_err(),
            "stale host"
        );
        s.hosts.get_mut("box").unwrap().ts = now;
        assert_eq!(admit(&s, "box", "o/r#1", &[], true, now), Ok(None));
        s.queued
            .insert("q1".into(), queued("box", "agent:box/s/l", 1, now));
        // No issue: a repeat is the same repo and the same args, so another title is queued.
        let a = |t: &str| ["spawn", "o/r", "--title", t].map(String::from).to_vec();
        s.queued.get_mut("q1").unwrap().request.target = "o/r".into();
        s.queued.get_mut("q1").unwrap().request.args = a("x");
        assert_eq!(
            admit(&s, "box", "o/r", &a("x"), false, now),
            Ok(Some("q1".into()))
        );
        assert_eq!(admit(&s, "box", "o/r", &a("y"), false, now), Ok(None));
        s.queued.get_mut("q1").unwrap().request.target = "o/r#1".into();
        s.queued.get_mut("q1").unwrap().request.args = Vec::new();
        assert_eq!(
            admit(&s, "box", "o/r#1", &[], true, now),
            Ok(Some("q1".into()))
        );
        assert_eq!(admit(&s, "box", "o/r#2", &[], true, now), Ok(None));
        // Another up host repeating the target is told of the entry, not given a second one.
        let other = s.hosts["box"].clone();
        s.hosts.insert("box2".into(), other);
        assert_eq!(
            admit(&s, "box2", "o/r#1", &[], true, now),
            Ok(Some("q1".into()))
        );
        // Once the holder is down, its entry no longer blocks the other host.
        s.hosts.get_mut("box").unwrap().ts = now - Duration::minutes(5);
        assert_eq!(admit(&s, "box2", "o/r#1", &[], true, now), Ok(None));
    }

    #[test]
    fn a_queued_entry_that_is_not_the_kept_spawn_shape_is_never_run() {
        let now = Utc::now();
        let with = |args: &[&str]| {
            let mut q = queued("box", "agent:box/s/l", 1, now);
            q.request.args = args.iter().map(|a| a.to_string()).collect();
            q
        };
        assert_eq!(shape(&with(&["spawn", "o/r#1", "--scope", "docs"])), Ok(()));
        assert_eq!(
            shape(&with(&["--instance", "x", "--project=p", "spawn", "o/r#1"])),
            Ok(())
        );
        for bad in [
            &["kill", "1234"][..],
            &["spawn", "o/r#2"],
            &["spawn"],
            &["--hub", "h", "spawn", "o/r#1"],
            &["--instance", "spawn", "o/r#1"],
            &["spawn", "o/r#1", "--as", "agent:x/s/y"],
            &["spawn", "o/r#1", "--as=agent:x/s/y"],
            &["spawn", "o/r#1", "--queued", "01Q"],
            &["spawn", "o/r#1", "--queued=01Q"],
        ] {
            assert!(shape(&with(bad)).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn the_retry_is_the_same_spawn_written_as_its_requester_and_never_queued_again() {
        let q = queued("box", "agent:box/s/l", 1, Utc::now());
        assert_eq!(
            retry_args("01Q", &q),
            [
                "--as",
                "agent:box/s/l",
                "spawn",
                "o/r#1",
                "--scope",
                "docs only",
                "--no-queue",
                "--no-wait",
                "--queued",
                "01Q"
            ]
        );
    }
}
