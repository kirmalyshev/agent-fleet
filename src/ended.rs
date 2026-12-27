//! Whether a session that ran in a pane has ended for good (#2409), for a program that can move
//! one away from its pane (`Program::detaching`). Asked with what was kept before `/exit`.
//!
//! [`capture`] keeps it, [`ask`] only looks, [`end`] ends what the program moved on. Anything that
//! cannot be read is not "ended".

use crate::mux::{Mux, herdr_call};
use crate::platform;
use crate::program::{self, Detaching, Live, Records};
use anyhow::{Context, Result, bail};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

/// A shell younger than this, or one that wrote output within it, still works.
const SHELL_QUIET: Duration = Duration::from_secs(10 * 60);
/// For a session told to stop to be gone from the records.
const STOP_WAIT: Duration = Duration::from_secs(30);
/// A process started this long after its record was written has only the pid.
const SAME_PROCESS_MS: i64 = 5_000;

/// What tells a pane's session apart, taken while the pane still holds it.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct Held {
    /// The program, by its `kind`.
    pub kind: String,
    /// The process in the pane, with its exact start.
    pub pid: u32,
    pub started: DateTime<Utc>,
    /// The session it says it holds: after a move to the background, the one before the move.
    pub session: String,
    /// The program's own folder of records.
    pub folder: PathBuf,
    /// The variable that moved that folder, when the process had it.
    #[serde(default)]
    pub folder_set: Option<String>,
    /// The executable it runs.
    pub program: PathBuf,
    /// Whether a shell's environment can be read here: without it, no shell can be named.
    #[serde(default)]
    pub sees_shells: bool,
}

#[derive(Debug, PartialEq)]
pub(crate) enum Answer {
    Ended,
    /// What still holds the conversation. `pane`: the process kept is still in front of the pane.
    Still {
        pane: bool,
        elsewhere: Vec<Other>,
    },
    /// Why it could not be told.
    Unknown(String),
}

/// A live session that holds the conversation outside the pane.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Other {
    pub live: Live,
    /// The program moved the pane's session there itself; else a person started it.
    pub moved: bool,
}

impl Other {
    fn name(&self) -> &str {
        self.live.job.as_deref().unwrap_or(&self.live.session)
    }
}

/// The program that keeps the records of `held`.
fn detaching(held: &Held) -> Result<&'static Detaching> {
    let program = program::Program::of(&held.kind).and_then(|p| p.detaching.as_ref());
    program.with_context(|| format!("\"{}\" keeps no records of its sessions", held.kind))
}

fn var(env: &[u8], key: &str) -> Option<String> {
    env.split(|&b| b == 0)
        .filter_map(|e| std::str::from_utf8(e).ok())
        .find_map(|e| e.strip_prefix(key)?.strip_prefix('='))
        .map(str::to_string)
}

/// Keeps what tells the session in `pane` apart. `Ok(None)`: no program there keeps records of
/// its sessions, and the pane at its shell is the whole proof.
pub(crate) async fn capture(sock: &Mux, pane: &str) -> Result<Option<Held>> {
    if !sock.has_processes(pane) {
        return Ok(None);
    }
    let got = herdr_call(sock, "pane.process_info", json!({ "pane_id": pane })).await?;
    let Some(shell) = got["process_info"]["shell_pid"].as_u64() else {
        bail!("herdr names no shell for {pane}");
    };
    held_under(shell as u32, &platform::processes())
}

/// The session of the process nearest under `shell` that wrote a record of one.
fn held_under(shell: u32, procs: &HashMap<u32, platform::Proc>) -> Result<Option<Held>> {
    // Every process is under pid 1: it is no pane's shell, and what runs under it is not the
    // pane's.
    if shell <= 1 {
        return Ok(None);
    }
    let mut queue = VecDeque::from([shell]);
    let mut seen = HashSet::from([shell]);
    while let Some(pid) = queue.pop_front() {
        let children = procs.iter().filter(|(_, p)| p.ppid == pid);
        queue.extend(children.map(|(&c, _)| c).filter(|&c| seen.insert(c)));
        let Some(env) = platform::environ(pid) else {
            continue;
        };
        let var = |key: &str| var(&env, key);
        for p in program::all() {
            let Some(d) = &p.detaching else { continue };
            let Some(folder) = (d.folder)(&var) else {
                continue;
            };
            let Some((session, since_ms)) = (d.held)(&folder, pid)? else {
                continue;
            };
            let started = platform::started_exact(pid)
                .with_context(|| format!("pid {pid} tells no start"))?;
            // A record older than the process is of one that had its pid before.
            if !same_process(started, since_ms) {
                continue;
            }
            return Ok(Some(Held {
                kind: p.kind.to_string(),
                pid,
                started,
                session,
                folder,
                folder_set: var(d.folder_var),
                program: platform::program_path(pid)
                    .with_context(|| format!("pid {pid} tells no program"))?,
                sees_shells: platform::environ(shell).is_some(),
            }));
        }
    }
    Ok(None)
}

/// Whether `screen` is a program's list of its sessions.
pub(crate) fn shows_list(screen: &str) -> bool {
    let all = program::all().iter();
    all.filter_map(|p| p.detaching.as_ref())
        .any(|d| (d.lists)(screen))
}

/// Whether the conversation of `held` runs outside its pane now.
pub(crate) fn elsewhere(held: &Held) -> bool {
    matches!(ask(held, false), Answer::Still { elsewhere, .. } if !elsewhere.is_empty())
}

/// Ends what the program moved on, waiting `turn` for one that is in a turn, and proves that
/// nothing holds the conversation. `Err` says why it may still run.
pub(crate) async fn finish_off(
    held: &Held,
    at_shell: bool,
    turn: Duration,
    look: Duration,
) -> Result<Vec<String>> {
    let deadline = tokio::time::Instant::now() + turn;
    let left = loop {
        let records = (detaching(held)?.records)(&held.folder)?;
        let in_turn = matches!(
            judge(held, false, &records, runs),
            Answer::Still { elsewhere, .. }
                if elsewhere.iter().any(|o| o.moved && !o.live.at_rest)
        );
        if in_turn && tokio::time::Instant::now() < deadline {
            tokio::time::sleep(look).await;
            continue;
        }
        break end(held).await?;
    };
    match ask(held, at_shell) {
        Answer::Ended => Ok(left),
        Answer::Still { .. } if !at_shell => Ok(left),
        Answer::Still { .. } => bail!("its process still runs"),
        Answer::Unknown(why) => bail!(why),
    }
}

/// Whether the process that wrote `live` still runs.
fn runs(live: &Live) -> bool {
    platform::started_exact(live.pid).is_some_and(|s| same_process(s, live.since_ms))
}

/// Whether the process that `started` then is the one that wrote a record at `since_ms`.
fn same_process(started: DateTime<Utc>, since_ms: i64) -> bool {
    started.timestamp_millis() <= since_ms.saturating_add(SAME_PROCESS_MS)
}

/// `held`'s session and every session the program moved it on to, and theirs.
fn lineage(session: &str, records: &Records) -> HashSet<String> {
    let mut all = HashSet::from([session.to_string()]);
    loop {
        let next = records.moved.iter().filter(|(from, _)| all.contains(from));
        let new: Vec<String> = next
            .map(|(_, to)| to.clone())
            .filter(|to| !all.contains(to))
            .collect();
        if new.is_empty() {
            return all;
        }
        all.extend(new);
    }
}

/// Looks, and ends nothing. `at_shell`: the multiplexer sees the pane back at its shell.
pub(crate) fn ask(held: &Held, at_shell: bool) -> Answer {
    let records = match detaching(held).and_then(|d| (d.records)(&held.folder)) {
        Ok(r) => r,
        Err(e) => return Answer::Unknown(format!("{e:#}")),
    };
    let pane = !at_shell && platform::started_exact(held.pid) == Some(held.started);
    judge(held, pane, &records, runs)
}

fn judge(held: &Held, pane: bool, records: &Records, runs: impl Fn(&Live) -> bool) -> Answer {
    let ours = lineage(&held.session, records);
    let elsewhere: Vec<Other> = records
        .live
        .iter()
        .filter(|l| l.pid != held.pid && ours.contains(&l.session) && runs(l))
        .map(|l| Other {
            live: l.clone(),
            moved: l.session != held.session,
        })
        .collect();
    match pane || !elsewhere.is_empty() {
        true => Answer::Still { pane, elsewhere },
        false => Answer::Ended,
    }
}

/// A shell that a session of the conversation started and that runs.
#[derive(Debug, Clone, PartialEq)]
struct Shell {
    pid: u32,
    started: Option<DateTime<Utc>>,
    /// When output of its session's shells was last written.
    wrote: Option<SystemTime>,
    what: String,
}

impl Shell {
    /// What is not known counts as working.
    fn works(&self, now: SystemTime) -> bool {
        let old = |t: SystemTime| now.duration_since(t).is_ok_and(|d| d >= SHELL_QUIET);
        !(self.started.map(SystemTime::from).is_some_and(old) && self.wrote.is_some_and(old))
    }
}

/// The newest change of a file in `dir`.
fn newest(dir: &Path) -> Option<SystemTime> {
    let entries = std::fs::read_dir(dir).ok()?;
    entries
        .filter_map(|e| std::fs::metadata(e.ok()?.path()).ok()?.modified().ok())
        .max()
}

/// The topmost processes that carry a session of `lineage` in their environment and are no
/// session themselves. One that was re-parented keeps it.
fn shells(d: &Detaching, lineage: &HashSet<String>, sessions: &HashSet<u32>) -> Vec<Shell> {
    let procs = platform::processes();
    let mut found: HashMap<u32, Shell> = HashMap::new();
    for (&pid, p) in &procs {
        if sessions.contains(&pid) {
            continue;
        }
        let Some(env) = platform::environ(pid) else {
            continue;
        };
        if var(&env, d.shell_session).is_none_or(|s| !lineage.contains(&s)) {
            continue;
        }
        let notes = var(&env, d.shell_notes).map(PathBuf::from);
        let shell = Shell {
            pid,
            started: p.started,
            wrote: notes.and_then(|n| newest(&n.parent()?.join("tasks"))),
            what: p.args.clone().unwrap_or_else(|| p.name.clone()),
        };
        found.insert(pid, shell);
    }
    let pids: HashSet<u32> = found.keys().copied().collect();
    let mut top: Vec<Shell> = found
        .into_values()
        .filter(|s| procs.get(&s.pid).is_none_or(|p| !pids.contains(&p.ppid)))
        .collect();
    top.sort_by_key(|s| s.pid);
    top
}

fn listed(shells: &[Shell]) -> String {
    let one = |s: &Shell| {
        let what: String = s.what.chars().take(80).collect();
        format!("pid {} ({what})", s.pid)
    };
    shells.iter().map(one).collect::<Vec<_>>().join(", ")
}

const UNSEEN_SHELLS: &str = "a command the old session started may still run: its shells could \
                             not be looked up on this machine";

/// Why nothing of `elsewhere` may be ended now, or `Ok`.
fn may_end(elsewhere: &[Other], shells: &[Shell], now: SystemTime) -> Result<()> {
    for o in elsewhere {
        if !o.moved || o.live.job.is_none() {
            bail!(
                "session {} holds this conversation and was not moved there by the program: it is \
                 not the fleet's to end",
                o.name()
            );
        }
        if !o.live.at_rest {
            bail!("session {} is in a turn", o.name());
        }
    }
    let busy: Vec<Shell> = shells.iter().filter(|s| s.works(now)).cloned().collect();
    if !busy.is_empty() {
        bail!(
            "a shell of it still works, or is younger than {} min: {}",
            SHELL_QUIET.as_secs() / 60,
            listed(&busy)
        );
    }
    Ok(())
}

async fn run(held: &Held, d: &Detaching, command: &str, job: &str) {
    let mut c = tokio::process::Command::new(&held.program);
    c.args([command, job]);
    if let Some(dir) = &held.folder_set {
        c.env(d.folder_var, dir);
    }
    // What the records say afterwards counts, not the exit code.
    match c.output().await {
        Ok(o) if o.status.success() => {}
        Ok(o) => eprintln!(
            "agent-fleet: {command} {job}: {}: {}",
            o.status,
            String::from_utf8_lossy(&o.stderr).trim()
        ),
        Err(e) => eprintln!("agent-fleet: {command} {job}: {e}"),
    }
}

/// Ends the sessions the program moved the conversation to, when all of them are at rest and no
/// shell of theirs works; else ends nothing and says why. What it had to leave comes back.
pub(crate) async fn end(held: &Held) -> Result<Vec<String>> {
    let d = detaching(held)?;
    let records = (d.records)(&held.folder)?;
    let elsewhere = match judge(held, false, &records, runs) {
        Answer::Still { elsewhere, .. } => elsewhere,
        Answer::Ended => return Ok(Vec::new()),
        Answer::Unknown(why) => bail!(why),
    };
    let sessions: HashSet<u32> = records
        .live
        .iter()
        .map(|l| l.pid)
        .chain([held.pid])
        .collect();
    let shells = shells(d, &lineage(&held.session, &records), &sessions);
    may_end(&elsewhere, &shells, SystemTime::now())?;
    let mut left = Vec::new();
    if !held.sees_shells {
        left.push(UNSEEN_SHELLS.to_string());
    }
    for o in &elsewhere {
        let Some(job) = &o.live.job else { continue };
        run(held, d, d.stop, job).await;
        // `remove` also takes a worktree of the session's own, and a shell it started before the
        // move: only where neither can be lost.
        if o.live.own_worktree || !held.sees_shells {
            left.push(format!("session {job} is stopped and stays listed"));
        } else {
            run(held, d, d.remove, job).await;
        }
    }
    let deadline = tokio::time::Instant::now() + STOP_WAIT;
    loop {
        match judge(held, false, &(d.records)(&held.folder)?, runs) {
            Answer::Ended => return Ok(left),
            Answer::Unknown(why) => bail!(why),
            Answer::Still { elsewhere, .. } if tokio::time::Instant::now() >= deadline => {
                let names: Vec<&str> = elsewhere.iter().map(Other::name).collect();
                bail!("session {} did not end", names.join(", "));
            }
            Answer::Still { .. } => tokio::time::sleep(Duration::from_millis(500)).await,
        }
    }
}

#[cfg(test)]
mod tests;
