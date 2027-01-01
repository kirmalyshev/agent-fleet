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
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

pub(crate) mod unproved;

/// What a terminal program sets in its panes. A server started from a chat hands the chat's
/// thread id on to every pane it opens, so who has one of these is in no chat.
pub(crate) const PANE_MARKS: [&str; 3] = ["HERDR_PANE_ID", "TMUX_PANE", "ORCA_PANE_KEY"];

/// A shell younger than this, or one that wrote output within it, still works.
const SHELL_QUIET: Duration = Duration::from_secs(10 * 60);
/// For a session told to stop to be gone from the records.
const STOP_WAIT: Duration = Duration::from_secs(if cfg!(test) { 2 } else { 30 });
/// A process started this long after its record was written has only the pid.
const SAME_PROCESS_MS: i64 = 5_000;

/// What tells a pane's session apart, taken while the pane still holds it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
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
    /// What in its environment says which pane, and which agent, a process is.
    #[serde(default)]
    pub marks: BTreeMap<String, String>,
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

/// The variables that say which pane, and so which agent, a process writes as.
fn marks(var: impl Fn(&str) -> Option<String>) -> BTreeMap<String, String> {
    let more = [
        "HERDR_SESSION",
        "HERDR_SOCKET_PATH",
        "TMUX",
        "AGENT_FLEET_AGENT",
    ];
    PANE_MARKS
        .into_iter()
        .chain(more)
        .filter_map(|k| Some((k.to_string(), var(k).filter(|v| !v.is_empty())?)))
        .collect()
}

/// Whether a process with the marks `other` writes under the name of one with `mine`.
fn same_name(mine: &BTreeMap<String, String>, other: &BTreeMap<String, String>) -> bool {
    let both = |k: &str| mine.get(k).is_some_and(|v| other.get(k) == Some(v));
    let session =
        |m: &BTreeMap<String, String>| crate::agent_id::session_here(|k| m.get(k).cloned());
    // `$TMUX` is `socket,pid,session`: the socket names the server.
    let server = |m: &BTreeMap<String, String>| {
        m.get("TMUX")
            .and_then(|t| t.split(',').next())
            .map(str::to_string)
    };
    both("AGENT_FLEET_AGENT")
        || both("ORCA_PANE_KEY")
        || (both("HERDR_PANE_ID") && session(mine) == session(other))
        || (both("TMUX_PANE") && server(mine) == server(other))
}

/// Whether a process with the environment `env` was started in the herdr pane `pane` of `session`.
/// It keeps that variable for life, also once its pane was moved or closed.
pub(crate) fn of_herdr_pane(env: &[u8], pane: &str, session: &str) -> bool {
    let pane = [("HERDR_PANE_ID", pane), ("HERDR_SESSION", session)];
    let pane = pane.map(|(k, v)| (k.to_string(), v.to_string()));
    same_name(&pane.into(), &marks(|k| var(env, k)))
}

/// Whether the process of `live` carries the marks of `held`'s. What cannot be read does not.
fn carries(held: &Held, live: &Live) -> bool {
    platform::environ(live.pid).is_some_and(|env| same_name(&held.marks, &marks(|k| var(&env, k))))
}

/// A live session that holds the conversation outside the pane, or writes as its agent.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Other {
    pub live: Live,
    /// The program moved the pane's session there itself; else a person started it.
    pub moved: bool,
    /// Another conversation, which writes under this pane's name (#2617).
    pub stranger: bool,
}

impl Other {
    fn name(&self) -> &str {
        self.live.job.as_deref().unwrap_or(&self.live.session)
    }

    /// What it is and since when, so that the next one is known by the log (#3163). Its program
    /// alone of its command line: a prompt may stand there.
    fn told(&self) -> String {
        let pid = self.live.pid;
        let program = platform::program_path(pid);
        let program = program.as_deref().and_then(Path::file_name);
        let started = platform::started_exact(pid);
        let parent = platform::processes().get(&pid).map(|p| p.ppid);
        format!(
            "session {} {} (process {pid}, {}, started {}, parent {}{})",
            self.name(),
            match (self.stranger, self.moved) {
                (true, _) => "writes under the old coordinator's name",
                (_, true) => "is the old coordinator, moved to the background",
                _ => "holds the old coordinator's conversation",
            },
            program.map_or("program unknown".into(), |p| p.to_string_lossy()),
            started.map_or("?".into(), |t| t.format("%H:%M:%S UTC").to_string()),
            parent.map_or("?".into(), |p| p.to_string()),
            match self.live.job {
                Some(_) => ", a background job",
                None => "",
            },
        )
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
    match shell_of(sock, pane).await? {
        Some(shell) => held_of(shell),
        None => Ok(None),
    }
}

/// The shell of `pane`, where its multiplexer tells processes.
pub(crate) async fn shell_of(sock: &Mux, pane: &str) -> Result<Option<u32>> {
    if !sock.has_processes(pane) {
        return Ok(None);
    }
    let got = herdr_call(sock, "pane.process_info", json!({ "pane_id": pane })).await?;
    let Some(shell) = got["process_info"]["shell_pid"].as_u64() else {
        bail!("herdr names no shell for {pane}");
    };
    Ok(Some(shell as u32))
}

/// The session held under `shell`: it reads the process table, so it blocks.
pub(crate) fn held_of(shell: u32) -> Result<Option<Held>> {
    held_under(shell, &platform::processes())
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
                marks: marks(var),
            }));
        }
    }
    Ok(None)
}

/// What still holds a conversation, for a person and for the log.
pub(crate) fn what_runs(answer: &Answer) -> String {
    let Answer::Still { pane, elsewhere } = answer else {
        return "nothing of the old session runs".into();
    };
    let mut all: Vec<String> = elsewhere.iter().map(Other::told).collect();
    if *pane {
        all.push("the old session is still in its pane".into());
    }
    all.join("; ")
}

/// Whether the conversation of `held` runs outside its pane now; `Err` when that is not known.
pub(crate) fn elsewhere(held: &Held) -> Result<bool> {
    match ask(held, false) {
        Answer::Still { elsewhere, .. } => Ok(!elsewhere.is_empty()),
        Answer::Ended => Ok(false),
        Answer::Unknown(why) => bail!(why),
    }
}

/// [`capture`], where a pane that is gone holds no session.
async fn held_in(sock: &Mux, pane: &str) -> Result<Option<Held>> {
    match capture(sock, pane).await {
        Err(e) if crate::mux::mux_gone(&e, &["pane_not_found", "terminal_not_found"]) => Ok(None),
        held => held,
    }
}

/// Why the end of a session that is to be replaced is not proved.
#[derive(Debug)]
pub(crate) enum NotProved {
    /// A session is seen to run on.
    Stands(anyhow::Error),
    /// Nothing could be told: a record, or the pane's processes, cannot be read.
    Unread(anyhow::Error),
}

impl NotProved {
    pub(crate) fn why(self) -> anyhow::Error {
        match self {
            NotProved::Stands(why) | NotProved::Unread(why) => why,
        }
    }
}

/// Before the session in `pane` is replaced: what would refuse its end and does not pass by
/// itself, as a turn or a shell does. That is a session which is not the pane's own and writes
/// under its name, or records that cannot be read. Only looks. Returns what tells the pane's
/// session apart now, for [`end_moved`]: the pane may not tell it later.
pub(crate) async fn in_the_way(sock: &Mux, pane: &str) -> Result<Option<Held>, NotProved> {
    let held = held_in(sock, pane).await.map_err(NotProved::Unread)?;
    let Some(held) = held else {
        return Ok(None);
    };
    let found = match ask(&held, false) {
        Answer::Still { elsewhere, .. } => {
            let strangers: Vec<_> = elsewhere.into_iter().filter(|o| o.stranger).collect();
            may_end(&strangers, &[], SystemTime::now()).map_err(NotProved::Stands)
        }
        Answer::Ended => Ok(()),
        Answer::Unknown(why) => Err(NotProved::Unread(anyhow::anyhow!(why))),
    };
    found.map(|()| Some(held))
}

/// Ends what the program moved out of `pane`, waiting `turn` for one that is in a turn. A
/// session still in its pane is left alone: closing the pane ends it. Both sessions are asked
/// about: the one `noted` before the replacement was started, and the one the pane tells now. A
/// session moved in between leaves a pane that tells none, or another.
pub(crate) async fn end_moved(
    sock: &Mux,
    pane: &str,
    noted: Option<&Held>,
    turn: Duration,
) -> Result<Vec<String>, NotProved> {
    let now = held_in(sock, pane).await.map_err(NotProved::Unread)?;
    let mut left = Vec::new();
    for held in noted.into_iter().chain(&now) {
        if !elsewhere(held).map_err(NotProved::Unread)? {
            continue;
        }
        let ended = async {
            let more = finish_off(held, false, turn, Duration::from_secs(1)).await?;
            // Asked of a pane that still runs, `finish_off` leaves the last word to its caller.
            if elsewhere(held)? {
                bail!("it still runs outside its pane");
            }
            Ok(more)
        };
        left.extend(ended.await.map_err(NotProved::Stands)?);
    }
    Ok(left)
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
            judge(held, false, &records, runs, |l| carries(held, l)),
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
    judge(held, pane, &records, runs, |l| carries(held, l))
}

fn judge(
    held: &Held,
    pane: bool,
    records: &Records,
    runs: impl Fn(&Live) -> bool,
    carries: impl Fn(&Live) -> bool,
) -> Answer {
    let ours = lineage(&held.session, records);
    let elsewhere: Vec<Other> = records
        .live
        .iter()
        .filter(|l| l.pid != held.pid && runs(l))
        .filter_map(|l| {
            let stranger = !ours.contains(&l.session);
            (!stranger || carries(l)).then(|| Other {
                live: l.clone(),
                moved: !stranger && l.session != held.session,
                stranger,
            })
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
        // `rotate`'s own finishing process was started by the session it ends, and carries it.
        if sessions.contains(&pid) || own(&procs, pid) {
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

/// Whether `pid` is this process or one under it.
fn own(procs: &HashMap<u32, platform::Proc>, pid: u32) -> bool {
    let me = std::process::id();
    let mut seen = HashSet::new();
    let mut at = pid;
    while seen.insert(at) {
        if at == me {
            return true;
        }
        let Some(p) = procs.get(&at) else { break };
        at = p.ppid;
    }
    false
}

fn listed(shells: &[Shell]) -> String {
    let one = |s: &Shell| {
        let what: String = s.what.chars().take(80).collect();
        format!("pid {} ({what})", s.pid)
    };
    shells.iter().map(one).collect::<Vec<_>>().join(", ")
}

const UNSEEN: &str = "a command the old session started may still run, and another session may \
                      write under its name: neither could be looked up on this machine";

/// Said beside a result that rests on the pane alone, for a program that can move a session away.
pub(crate) const PANE_ONLY: &str = "the old session showed no record of itself, so the pane at its \
                                    shell was the only proof that it ended: look with claude agents";

/// For a session told to `stop` or `remove`; the records say afterwards what happened.
const COMMAND_WAIT: Duration = Duration::from_secs(30);

/// What could not be looked at for `held`, to be said beside "ended".
pub(crate) fn unseen(held: &Held) -> Option<&'static str> {
    (!held.sees_shells).then_some(UNSEEN)
}

/// Why nothing of `elsewhere` may be ended now, or `Ok`.
fn may_end(elsewhere: &[Other], shells: &[Shell], now: SystemTime) -> Result<()> {
    // Can be eased once a background session no longer takes the pane's name (#2619).
    if let Some(o) = elsewhere.iter().find(|o| o.stranger) {
        let name = o.name();
        // `stop` takes only a session with a job: any other is named by its process.
        let end = match &o.live.job {
            Some(job) => format!("claude stop {job}"),
            None => format!(
                "end it where it runs (process {}); `claude stop` takes no such session",
                o.live.pid
            ),
        };
        bail!(
            "session {name} writes under this pane's name, so a new session would be a second one \
             beside it. Claude Code gives every background session the pane of the one that \
             started its daemon, so it may have been started anywhere. It is not the fleet's to \
             end: look at its work, then: {end}"
        );
    }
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

fn command(held: &Held, d: &Detaching, command: &str, job: &str) -> tokio::process::Command {
    let mut c = tokio::process::Command::new(&held.program);
    c.args([command, job])
        .stdin(std::process::Stdio::null())
        .kill_on_drop(true);
    // The folder the old process used, not the one this process happens to have.
    match &held.folder_set {
        Some(dir) => c.env(d.folder_var, dir),
        None => c.env_remove(d.folder_var),
    };
    c
}

/// `Some`: why the command could not be started at all, an update's removed executable for one.
async fn run(held: &Held, d: &Detaching, what: &str, job: &str) -> Option<String> {
    // What the records say afterwards counts, not the exit code.
    match tokio::time::timeout(COMMAND_WAIT, command(held, d, what, job).output()).await {
        Ok(Ok(o)) if o.status.success() => {}
        Ok(Ok(o)) => eprintln!(
            "agent-fleet: {what} {job}: {}: {}",
            o.status,
            String::from_utf8_lossy(&o.stderr).trim()
        ),
        Ok(Err(e)) => {
            return Some(format!(
                "`{what}` could not be started: {}: {e}",
                held.program.display()
            ));
        }
        Err(_) => eprintln!(
            "agent-fleet: {what} {job}: no answer within {} s",
            COMMAND_WAIT.as_secs()
        ),
    }
    None
}

/// What is said of the quiet `shells` of a session that is ended.
fn shells_note(shells: &[Shell], removed: bool) -> Option<String> {
    let went = match removed {
        true => "a shell of the old session ended with it",
        false => "a shell of the old session may run on",
    };
    (!shells.is_empty()).then(|| format!("{went}: {}", listed(shells)))
}

/// Ends the sessions the program moved the conversation to, when all of them are at rest and no
/// shell of theirs works; else ends nothing and says why. What it had to leave comes back.
pub(crate) async fn end(held: &Held) -> Result<Vec<String>> {
    let d = detaching(held)?;
    let records = (d.records)(&held.folder)?;
    let elsewhere = match judge(held, false, &records, runs, |l| carries(held, l)) {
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
    let mut all_removed = true;
    let mut unstarted = None;
    for o in &elsewhere {
        let Some(job) = &o.live.job else { continue };
        unstarted = run(held, d, d.stop, job).await.or(unstarted);
        // `remove` also takes a worktree of the session's own, and a shell it started before the
        // move: only where neither can be lost.
        if o.live.own_worktree || !held.sees_shells {
            all_removed = false;
            left.push(format!("session {job} is stopped and stays listed"));
        } else {
            run(held, d, d.remove, job).await;
        }
    }
    // Quiet ones: `remove` ends them too, `stop` alone leaves one started before the move.
    left.extend(shells_note(&shells, all_removed));
    let deadline = tokio::time::Instant::now() + STOP_WAIT;
    loop {
        let now = (d.records)(&held.folder)?;
        match judge(held, false, &now, runs, |l| carries(held, l)) {
            Answer::Ended => return Ok(left),
            Answer::Unknown(why) => bail!(why),
            Answer::Still { elsewhere, .. } if tokio::time::Instant::now() >= deadline => {
                may_end(&elsewhere, &[], SystemTime::now())?;
                let names: Vec<&str> = elsewhere.iter().map(Other::name).collect();
                let why = unstarted.map(|w| format!(": {w}")).unwrap_or_default();
                bail!("session {} did not end{why}", names.join(", "));
            }
            Answer::Still { .. } => tokio::time::sleep(Duration::from_millis(500)).await,
        }
    }
}

#[cfg(test)]
mod tests;
