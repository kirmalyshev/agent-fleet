//! tmux behind the multiplexer port (`mux.rs`): herdr's vocabulary answered through the `tmux`
//! CLI, in herdr's reply shape. The fleet runs its own tmux server per instance
//! (`tmux -L agent-fleet-<instance>`, with no user config: `-f /dev/null`), never the person's
//! default one, and the host's fleet session is a tmux session there. A workspace is a tmux
//! window, marked `@fleet` when the fleet made it (only such a window or its panes is ever
//! closed); a pane is a tmux pane (`%N`), its fleet name the pane option `@fleet_name`.
//!
//! tmux knows no agents: a pane's agent is the shallowest `kill::agents` program of its process
//! tree (its own process first), its state the screen's verdict (`screen_status`), else
//! `unknown`. Only programs whose screen tells their state (`screen::readable`) are started. tmux pushes
//! no events, so presence is the shared poller's diffs (`mux::feed`), as on Orca. No agent
//! session ids, so no resume. A method with no tmux equivalent fails as `unknown_method`.

use std::collections::{HashMap, HashSet, VecDeque};
use std::ffi::OsString;
use std::path::Path;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use anyhow::{Context, Result, bail};
use serde_json::{Value, json};
use tokio::sync::watch;

use crate::cmdline::sh_quote;
use crate::mux::NotTaken;
use crate::mux::{CALL_TIMEOUT, Feed, Pane, Panes, Shot, WAIT_POLL, acted};

pub(super) mod view;

/// The pane option holding a pane's fleet name; the window option marking a fleet window and
/// the one holding the worktree `worktree.create` made for it.
const OPT_NAME: &str = "@fleet_name";
const OPT_FLEET: &str = "@fleet";
const OPT_WORKTREE: &str = "@fleet_worktree";

/// What parts the fields of a `-F` line. Printable: a client without UTF-8 writes `_` for a tab
/// or any other control character.
const SEP: &str = "|~|";

/// `display-message`'s "pid start_time" as an identity: anything else is none, as two empty
/// answers would else be "the same server".
fn server_id(out: &str) -> Result<String> {
    let mut words = out.split_whitespace().map(str::parse::<u64>);
    match (words.next(), words.next(), words.next()) {
        (Some(Ok(pid)), Some(Ok(started)), None) => Ok(format!("{pid} {started}")),
        _ => anyhow::bail!("tmux display-message: no pid and start time in {out:?}"),
    }
}

/// How often a poll reads the list again for a pane that is ending.
const ENDING_READS: u32 = 3;

/// One pane a line: the path last, since it alone may hold `SEP`. `#{pid}` is the server's.
const LIST_FMT: &str = "#{pane_id}|~|#{window_id}|~|#{pane_pid}|~|#{pane_current_command}|~|#{pane_dead}|~|#{pid}|~|#{@fleet_name}|~|#{pane_current_path}";

/// A `-F` line that starts with `id` and is not of its shape.
fn unreadable(line: &str) -> anyhow::Error {
    anyhow::anyhow!("tmux listed a line this cannot read: {line:?}")
}

/// `pane_current_command` of a pane at its shell.
const SHELLS: &[&str] = &["sh", "bash", "zsh", "dash", "ksh", "fish"];

/// A new session's size: tmux gives a detached one 80x24, too small for an agent's screen.
const SIZE: (&str, &str) = ("220", "50");

/// Longer text goes through a paste buffer: a tmux command line holds about 16 KB.
const TYPED_MAX: usize = 4_096;

/// One `list-panes` row of the session.
#[derive(Debug)]
struct Row {
    id: String,
    window: String,
    pid: u32,
    command: String,
    dead: bool,
    /// The tmux server's pid.
    server: u32,
    /// `@fleet_name`: what `agent.start` or `agent.rename` named it.
    name: Option<String>,
    cwd: String,
}

impl Row {
    fn parse(line: &str) -> Option<Row> {
        let f: Vec<&str> = line.split(SEP).collect();
        if f.len() < 8 {
            return None;
        }
        Some(Row {
            id: f[0].to_string(),
            window: f[1].to_string(),
            pid: f[2].parse().ok()?,
            command: f[3].to_string(),
            dead: f[4] == "1",
            server: f[5].parse().ok()?,
            name: Some(f[6].to_string()).filter(|n| !n.is_empty()),
            cwd: f[7..].join(SEP),
        })
    }
}

/// The agent program running in the pane whose process is `pid`: the shallowest
/// `kill::agents` process of its tree, `pid` itself first, so an agent's own child program (a
/// codex under claude) is not taken for the pane's agent.
fn agent_in(t: &crate::kill::Table, pid: u32) -> Option<&'static str> {
    agent_proc(t, pid).map(|(_, kind)| kind)
}

/// Asked right before keys that end in Enter (#2851): a program that just ended leaves its
/// shell in the pane, and the text would run there. The question the Panes tab asks.
pub(super) async fn agent_runs(shell: u32) -> Result<()> {
    let table = tokio::task::spawn_blocking(crate::kill::names).await;
    let Some(table) = table.ok().and_then(Result::ok) else {
        return Err(NotTaken("agent_not_ready: the processes cannot be read".into()).into());
    };
    match agent_in(&table, shell) {
        Some(_) => Ok(()),
        None => Err(NotTaken("agent_not_ready: no agent program runs in the pane".into()).into()),
    }
}

/// `agent_in`, with the agent's own pid.
fn agent_proc(t: &crate::kill::Table, pid: u32) -> Option<(u32, &'static str)> {
    let agent = |p: u32| {
        t.get(&p)
            .and_then(|proc_| crate::program::Program::of_process(&proc_.name))
            // The kind is what herdr calls it, not the process name.
            .map(|program| (p, program.kind))
    };
    if let Some(a) = agent(pid) {
        return Some(a);
    }
    let mut children: HashMap<u32, Vec<u32>> = HashMap::new();
    for (&c, p) in t {
        children.entry(p.ppid).or_default().push(c);
    }
    let mut todo = VecDeque::from([pid]);
    let mut seen = HashSet::from([pid]);
    while let Some(p) = todo.pop_front() {
        let mut kids = children.get(&p).cloned().unwrap_or_default();
        kids.sort_unstable();
        for c in kids {
            if !seen.insert(c) {
                continue;
            }
            if let Some(a) = agent(c) {
                return Some(a);
            }
            todo.push_back(c);
        }
    }
    None
}

/// Whether `agent` is still an agent program under `pane`, read of the few processes between them
/// alone: what `agent_in` would find again, with no program started (#1748). `false` also where
/// that cannot be told (a Cursor under another name): the caller then looks again.
fn still_under(pane: u32, agent: u32) -> bool {
    let stat = |pid: u32| crate::platform::glance(pid).map(|g| (g.name, g.zombie, g.ppid));
    let Some((comm, dead, mut parent)) = stat(agent) else {
        return false;
    };
    if dead || !crate::kill::agents().contains(&comm.as_str()) {
        return false;
    }
    let mut at = agent;
    while at != pane {
        if parent <= 1 {
            return false;
        }
        at = parent;
        if at != pane {
            let Some((.., above)) = stat(at) else {
                return false;
            };
            parent = above;
        }
    }
    true
}

/// What the screen proves of a `kind` agent's state, in herdr's words (`state_on_screen`).
fn screen_status(kind: &str, screen: &str) -> &'static str {
    use crate::event::AgentState;
    match crate::program::screen::state_on_screen(kind, screen) {
        Some(AgentState::Idle) => "idle",
        Some(AgentState::Working) => "working",
        Some(AgentState::Blocked) => "blocked",
        Some(AgentState::Done) => "done",
        Some(AgentState::Unknown) | None => "unknown",
    }
}

/// herdr's key name as tmux's; an unknown one is refused before anything is typed (tmux would
/// type an unknown name literally).
fn key_name(k: &str) -> Result<String> {
    if let Some(c) = k.strip_prefix("ctrl+")
        && c.len() == 1
    {
        return Ok(format!("C-{c}"));
    }
    Ok(match k {
        "enter" => "Enter",
        "escape" | "esc" => "Escape",
        "tab" => "Tab",
        "backspace" => "BSpace",
        "up" => "Up",
        "down" => "Down",
        "left" => "Left",
        "right" => "Right",
        _ => return Err(NotTaken(format!("invalid_key: {k:?}")).into()),
    }
    .to_string())
}

/// An argument as tmux must get it: one ending in `;` would end the tmux command there, so its
/// last `;` goes as `\;`, which tmux reads back as that `;` (tmux(1), COMMANDS).
fn arg(a: &str) -> String {
    match a.strip_suffix(';') {
        Some(rest) => format!("{rest}\\;"),
        None => a.to_string(),
    }
}

/// A renamed agent's window name: `new`, with the ` #<issue>` a spawn gave the window
/// (`spawn::label_of`) kept.
fn window_renamed(old: &str, new: &str) -> String {
    match old.rsplit_once(" #") {
        Some((_, n)) if !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()) => {
            format!("{new} #{n}")
        }
        _ => new.to_string(),
    }
}

/// The variables a tmux command must not carry: the first command starts the server, and the
/// server's environment is every pane's. A host started in a herdr pane would hand its own
/// `HERDR_*` pane identity (and a `TMUX` of another server) to every agent.
fn scrubbed(keys: impl Iterator<Item = OsString>) -> Vec<OsString> {
    keys.filter(|k| {
        let k = k.to_string_lossy();
        k.starts_with("HERDR_") || k == "TMUX" || k == "TMUX_PANE"
    })
    .collect()
}

/// Whether a failed tmux command's words say that no server is there: none runs, it has no
/// session left, or it ended while it was asked.
pub(crate) fn server_gone(err: &str) -> bool {
    let words = [
        "no server running",
        // A server with no session left (`exit-empty off`) resolves no target at all.
        "no current target",
        // The connection ended before the reply: the server shut down (killed, or exiting empty
        // before `exit-empty off`) or died. tmux 3.4 and 3.6 say the same of both.
        "server exited unexpectedly",
    ];
    // Only a socket that is not there, or that nobody listens on: a path too long, or a file
    // that is no socket, is a broken setup, not an empty server.
    let no_socket = err.contains("error connecting to")
        && (err.contains("(No such file or directory)") || err.contains("(Connection refused)"));
    no_socket || words.iter().any(|w| err.contains(w))
}

/// A failed `tmux what -t target`: a target tmux cannot find — gone with its window, its
/// session or its whole server — is `NotTaken` and named herdr's way (`pane_not_found`,
/// `workspace_not_found`, `session_not_found`): tmux did nothing. Any other failure, a socket
/// tmux cannot use included, is a real error that may come after tmux acted.
fn refusal(what: &str, target: &str, err: &str) -> anyhow::Error {
    let missing = [
        "can't find pane",
        "can't find window",
        "can't find session",
        "no such pane",
        "no such window",
        "no such session",
    ];
    if !server_gone(err) && !missing.iter().any(|m| err.contains(m)) {
        return anyhow::anyhow!("tmux {what}: {err}");
    }
    let code = match target.chars().next() {
        Some('%') => "pane_not_found",
        Some('@') => "workspace_not_found",
        _ => "session_not_found",
    };
    NotTaken(format!("tmux {what}: {code}: {err}")).into()
}

/// tmux, on the fleet's own server.
pub struct Tmux {
    /// Test: how long a poll waits between its pane list and the process table.
    #[cfg(test)]
    pub(crate) after_rows: AtomicU64,
    /// Test: how much longer a read of the process table takes.
    #[cfg(test)]
    pub(crate) slow_table: AtomicU64,
    /// How many processes of the last list had their arguments read.
    #[cfg(test)]
    args_read: AtomicU64,
    /// The server's name (`tmux -L`).
    socket: String,
    /// Where `setup --service` puts the unit of that server. With one there, only it starts
    /// the server (#1901).
    unit: std::path::PathBuf,
    /// Test: what the unit says, in place of systemd's word.
    #[cfg(test)]
    pub(crate) unit_says: std::sync::Mutex<Option<crate::service_unit::Away>>,
    /// The tmux session: the host's fleet session.
    session: String,
    /// The fleet instance its panes' `agent-fleet` talks to (`spawn::pane_identity`).
    pub(crate) instance: String,
    /// Starts of the skipped unit since its server last answered.
    unit_starts: AtomicU32,
    /// The server's pid as the last listing gave it; 0 while there is none.
    server: AtomicU32,
    feed: OnceLock<watch::Sender<Shot>>,
}

impl std::fmt::Debug for Tmux {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.describe())
    }
}

/// The name `tmux -L` takes for the server of `instance`: its socket is
/// `<TMUX_TMPDIR>/tmux-<uid>/<name>`.
pub(crate) fn server_name(instance: &str) -> String {
    format!("agent-fleet-{instance}")
}

impl Tmux {
    /// The fleet `session` of `instance`, on the instance's server `agent-fleet-<instance>`.
    /// tmux reads `.` and `:` in a target as its window and pane parts, so a session named
    /// with one could never be found again: refused.
    pub fn new(instance: &str, session: &str) -> Result<Self> {
        if session.is_empty() || session.contains(['.', ':']) {
            bail!("session {session:?}: tmux cannot target a session named with `.` or `:`");
        }
        let unit = crate::service_unit::dir()
            .unwrap_or_default()
            .join(crate::service_unit::name(instance, "tmux"));
        Ok(Self {
            unit,
            #[cfg(test)]
            unit_says: std::sync::Mutex::default(),
            socket: server_name(instance),
            session: session.to_string(),
            instance: instance.to_string(),
            unit_starts: AtomicU32::new(0),
            server: AtomicU32::new(0),
            #[cfg(test)]
            after_rows: AtomicU64::new(0),
            #[cfg(test)]
            slow_table: AtomicU64::new(0),
            #[cfg(test)]
            args_read: AtomicU64::new(0),
            feed: OnceLock::new(),
        })
    }

    /// Test: this server under the unit file `file`, which says `says`.
    #[cfg(test)]
    pub(crate) fn under_unit(
        mut self,
        file: &std::path::Path,
        says: crate::service_unit::Away,
    ) -> Self {
        self.unit = file.to_path_buf();
        self.unit_says = std::sync::Mutex::new(Some(says));
        self
    }

    /// This server as if there were no unit: none of its commands leaves the server to one, and
    /// none is started.
    pub(crate) fn leave_unit(&mut self) {
        self.unit = std::path::PathBuf::new();
    }

    /// The name of its server, as `-L` takes it.
    pub(crate) fn server_name(&self) -> &str {
        &self.socket
    }

    /// The command that shows a person the fleet's session, for a shell.
    pub(crate) fn attach_command(&self) -> String {
        let (server, session) = (sh_quote(&self.socket), sh_quote(&self.session));
        format!("tmux -L {server} attach -t {session}")
    }

    /// `<server>/<session>`, for the host's start line: `tmux -L <server> attach -t <session>`.
    pub fn describe(&self) -> String {
        format!("{}/{}", self.socket, self.session)
    }

    /// Whether `pid` runs in one of this server's panes: under its server process. Only the
    /// fleet's server: a person's own tmux is not the fleet's. No server known, no pane.
    pub fn holds(&self, procs: &crate::scan::Procs, pid: u32) -> bool {
        match self.server.load(Ordering::Relaxed) {
            0 => false,
            s => procs.under_any(pid, &HashSet::from([s])),
        }
    }

    /// The session as an exact target (a bare name would match a prefix).
    fn target(&self) -> String {
        format!("={}", self.session)
    }

    /// `tmux <args>`'s stdout. A CLI that never ran, or a target tmux cannot find, is
    /// `NotTaken` (`refusal`).
    async fn run(&self, args: &[&str]) -> Result<String> {
        self.run_in(args, None).await
    }

    /// `tmux` on the fleet's server with `args`, without the host's pane env. It runs in `/`:
    /// the first call starts the server, which keeps that cwd for its whole life (it outlives
    /// its last session). Started inside a tree, it would sit there as a stray the orphan scan
    /// could offer to kill, and every fleet pane with it. Each window gets its own `-c`.
    fn command(&self, args: &[&str]) -> tokio::process::Command {
        // The first `new-session` starts the server: outside the scope of a limited agent's
        // command, when this is one (#2216). A server that runs already stays where it is.
        let wrap = match args.first() {
            Some(&"new-session") => {
                let tmp = std::env::var_os("TMUX_TMPDIR").map(std::path::PathBuf::from);
                crate::limits::start_outside(tmp.as_deref())
            }
            _ => Vec::new(),
        };
        let mut cmd = match wrap.split_first() {
            Some((first, rest)) => {
                let mut c = tokio::process::Command::new(first);
                c.args(rest).arg("tmux");
                c
            }
            None => tokio::process::Command::new("tmux"),
        };
        for k in scrubbed(std::env::vars_os().map(|(k, _)| k)) {
            cmd.env_remove(k);
        }
        // `-u`: without UTF-8 the screen read back has `_` for its boxes and prompts.
        cmd.args(["-u", "-L", &self.socket, "-f", "/dev/null"]);
        // A server started here would hold the socket its unit's needs, inside the service of
        // whoever asked.
        if crate::service_unit::made(&self.unit) {
            cmd.arg("-N");
        }
        cmd.args(args.iter().map(|a| arg(a))).current_dir("/");
        cmd
    }

    async fn run_in(&self, args: &[&str], stdin: Option<&str>) -> Result<String> {
        self.run_then(args, &[], stdin).await
    }

    /// `run_in`, with a second command in the same client: one process less for a typed key
    /// (#1748). A failed first command leaves the second unrun.
    async fn run_then(&self, args: &[&str], then: &[&str], stdin: Option<&str>) -> Result<String> {
        use tokio::io::AsyncWriteExt;
        let what = args.first().copied().unwrap_or_default();
        let target = args
            .iter()
            .position(|a| *a == "-t")
            .and_then(|i| args.get(i + 1))
            .copied()
            .unwrap_or_default();
        let mut cmd = self.command(args);
        if !then.is_empty() {
            // Its own `;` argument is what tmux splits commands at.
            cmd.arg(";").args(then.iter().map(|a| arg(a)));
        }
        cmd.stdin(if stdin.is_some() {
            std::process::Stdio::piped()
        } else {
            std::process::Stdio::null()
        })
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true);
        let out = tokio::time::timeout(CALL_TIMEOUT, async {
            let mut child = cmd.spawn()?;
            if let (Some(text), Some(mut w)) = (stdin, child.stdin.take()) {
                w.write_all(text.as_bytes()).await?;
            }
            child.wait_with_output().await
        })
        .await
        .with_context(|| format!("tmux {what}: no answer in {CALL_TIMEOUT:?}"))?
        .map_err(|e| {
            let why = format!("run tmux: {e}");
            match e.kind() {
                std::io::ErrorKind::NotFound | std::io::ErrorKind::PermissionDenied => {
                    anyhow::Error::from(NotTaken(why))
                }
                _ => anyhow::anyhow!(why),
            }
        })?;
        if !out.status.success() {
            return Err(refusal(
                what,
                target,
                String::from_utf8_lossy(&out.stderr).trim(),
            ));
        }
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    }

    /// The session's panes; none when there is no session or no server yet.
    async fn rows(&self) -> Result<Vec<Row>> {
        let rows: Vec<Row> = match self
            .run(&["list-panes", "-s", "-t", &self.target(), "-F", LIST_FMT])
            .await
        {
            // A line with no pane id is the rest of a path with a newline in it.
            Ok(out) => out
                .lines()
                .filter(|l| l.starts_with('%'))
                .map(|l| Row::parse(l).ok_or_else(|| unreadable(l)))
                .collect::<Result<_>>()?,
            Err(e) if crate::mux::mux_gone(&e, &["session_not_found"]) => Vec::new(),
            Err(e) => return Err(e),
        };
        self.server
            .store(rows.first().map_or(0, |r| r.server), Ordering::Relaxed);
        Ok(rows)
    }

    /// The server's pid and start time: it answers with no session left too.
    pub(super) async fn server(&self) -> Result<String> {
        let out = self
            .run(&["display-message", "-p", "#{pid} #{start_time}"])
            .await?;
        server_id(&out)
    }

    /// The unit's name and word while its server does not answer; `None`: it answers, or there
    /// is no unit, and then a window starts a server.
    pub(crate) async fn away(&self) -> Option<(String, crate::service_unit::Away)> {
        let name = self.unit_without_server().await?;
        #[cfg(test)]
        if let Some(says) = *self.unit_says.lock().unwrap() {
            return Some((name, says));
        }
        let says = crate::service_unit::ask(&name).await;
        let starts = self.unit_starts.load(Ordering::Relaxed);
        Some((name, crate::service_unit::answer(&says, starts)))
    }

    /// The unit's name, while there is a unit and its server does not answer.
    async fn unit_without_server(&self) -> Option<String> {
        if !crate::service_unit::made(&self.unit) {
            return None;
        }
        match self.server().await {
            Ok(_) => {
                self.unit_starts.store(0, Ordering::Relaxed);
                return None;
            }
            // Any other fault is the window's to report.
            Err(e) if !e.is::<NotTaken>() => return None,
            Err(_) => {}
        }
        Some(self.unit.file_name()?.to_string_lossy().into_owned())
    }

    /// Starts the unit whose start was skipped, now that no server answers; says what it did.
    /// The one place that does: [`Tmux::away`] only asks.
    pub(crate) async fn start_skipped_unit(&self) -> Option<String> {
        use crate::service_unit as unit;
        let name = self.unit_without_server().await?;
        let starts = self.unit_starts.load(Ordering::Relaxed);
        if !unit::due(&unit::ask(&name).await, starts) {
            return None;
        }
        self.unit_starts.store(starts + 1, Ordering::Relaxed);
        let mut said = match unit::start(&name).await {
            Ok(()) => format!("started {name}: its start was skipped, and its server is gone"),
            Err(e) => format!("{name} could not be started: {e:#}"),
        };
        if starts + 1 == unit::SKIPPED_STARTS {
            said.push_str("; no more tries until a server answers");
        }
        Some(said)
    }

    /// The pid of a server that answers beside its unit, which did not start it.
    pub(crate) async fn outside_its_unit(&self) -> Option<String> {
        if !crate::service_unit::made(&self.unit) {
            return None;
        }
        let server = self.server().await.ok()?;
        let pid = server.split_whitespace().next()?.to_string();
        let name = self.unit.file_name()?.to_str()?;
        let main = crate::service_unit::property(name, "MainPID").await;
        (!main.is_empty() && main != pid).then_some(pid)
    }

    /// Whether the session has `pane`.
    pub(super) async fn lists(&self, pane: &str) -> Result<bool> {
        Ok(self.rows().await?.iter().any(|r| r.id == pane))
    }

    async fn screen(&self, pane: &str) -> Result<String> {
        self.run(&["capture-pane", "-p", "-t", pane]).await
    }

    /// Each row with its agent and that agent's state.
    async fn panes(&self) -> Result<Vec<(Row, Pane)>> {
        let mut rows = self.rows().await?;
        #[cfg(test)]
        tokio::time::sleep(Duration::from_millis(
            self.after_rows.load(Ordering::Relaxed),
        ))
        .await;
        // Only who runs under whom, by name: `kill::table` also reads arguments and services,
        // one `ps` for each `agent-fleet` process, at every list (#2529).
        let t = tokio::task::spawn_blocking(crate::kill::names)
            .await
            .context("ps")??;
        #[cfg(test)]
        self.args_read.store(
            t.values().filter(|p| p.args.is_some()).count() as u64,
            Ordering::Relaxed,
        );
        #[cfg(test)]
        tokio::time::sleep(Duration::from_millis(
            self.slow_table.load(Ordering::Relaxed),
        ))
        .await;
        // A row with a pid no process has is a pane on its way out, not one its agent left
        // (a live shell is in the table): ask again until tmux drops it.
        for _ in 0..ENDING_READS {
            let ending = |r: &Row| !r.dead && !t.contains_key(&r.pid);
            if !rows.iter().any(ending) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
            let now = self.rows().await?;
            rows.retain(|r| !ending(r) || now.iter().any(|n| n.id == r.id));
        }
        let mut out = Vec::with_capacity(rows.len());
        for r in rows {
            // A dead pane's pid is stale: it proves no agent.
            let kind = (!r.dead).then(|| agent_in(&t, r.pid)).flatten();
            let status = match kind {
                Some(k) => self
                    .screen(&r.id)
                    .await
                    .map_or("unknown", |s| screen_status(k, &s)),
                None => "unknown",
            };
            let pane = Pane {
                name: r.name.clone(),
                cwd: r.cwd.clone(),
                kind: kind.map(str::to_string),
                status,
                server: r.server,
            };
            out.push((r, pane));
        }
        Ok(out)
    }

    async fn poll(&self) -> Result<Panes> {
        Ok(self
            .panes()
            .await?
            .into_iter()
            .map(|(r, p)| (r.id, p))
            .collect())
    }

    /// The pane `target` names: its id, else its fleet name.
    async fn pane(&self, target: &str) -> Result<(Row, Pane)> {
        let panes = self.panes().await?;
        let at = panes.iter().position(|(r, _)| r.id == target).or_else(|| {
            panes
                .iter()
                .position(|(_, p)| p.name.as_deref() == Some(target))
        });
        match at {
            Some(i) => Ok(panes.into_iter().nth(i).unwrap()),
            None => Err(NotTaken(format!("pane_not_found: no tmux pane {target:?}")).into()),
        }
    }

    /// `text` as one submission: `send-keys -l` for one short line, a bracketed paste from a
    /// buffer of this call's own for more (a typed newline would submit mid-text).
    async fn type_text(&self, pane: &str, text: &str) -> Result<()> {
        static BUFFERS: AtomicU64 = AtomicU64::new(0);
        if text.is_empty() {
            return Ok(());
        }
        if !text.contains('\n') && text.len() <= TYPED_MAX {
            return self
                .run(&["send-keys", "-t", pane, "-l", "--", text])
                .await
                .map(|_| ());
        }
        let buf = format!(
            "agent-fleet-{}-{}",
            std::process::id(),
            BUFFERS.fetch_add(1, Ordering::Relaxed)
        );
        self.run_in(&["load-buffer", "-b", &buf, "-"], Some(text))
            .await?;
        // No `-S`, unlike the pane view: this is a message, not keys. tmux 3.8a spells out its
        // control characters but newline, tab, CR, BS and BEL, so none of it can end the
        // bracketed paste early.
        self.run(&["paste-buffer", "-d", "-p", "-b", &buf, "-t", pane])
            .await
            .map(|_| ())
    }

    /// herdr's `keys`, each checked before any is sent.
    async fn send_keys(&self, pane: &str, keys: &Value) -> Result<()> {
        let keys = keys
            .as_array()
            .into_iter()
            .flatten()
            .map(|k| key_name(k.as_str().unwrap_or_default()))
            .collect::<Result<Vec<_>>>()?;
        if keys.is_empty() {
            return Ok(());
        }
        let mut args = vec!["send-keys", "-t", pane];
        args.extend(keys.iter().map(String::as_str));
        self.run(&args).await.map(|_| ())
    }

    /// Closes window `win` the fleet just opened and cannot answer for: best effort, logged.
    async fn discard(&self, win: &str) {
        if let Err(e) = self.run(&["kill-window", "-t", win]).await {
            eprintln!("agent-fleet host: tmux: close the window {win} left half made: {e:#}");
        }
    }

    /// A fleet window in `cwd`, as `workspace.create` answers: the session's first window
    /// when there is no session yet. A window that cannot be marked the fleet's is closed.
    async fn window_in(&self, cwd: &str, label: &str) -> Result<Value> {
        let fmt = "#{window_id} #{pane_id} #{pid}";
        let fresh = self
            .run(&[
                "new-session",
                "-d",
                "-P",
                "-F",
                fmt,
                "-s",
                &self.session,
                "-n",
                label,
                "-c",
                cwd,
                "-x",
                SIZE.0,
                "-y",
                SIZE.1,
            ])
            .await;
        let made = match fresh {
            Ok(m) => m,
            // Made meanwhile, or there already.
            Err(e) if format!("{e:#}").contains("duplicate session") => {
                let at = format!("{}:", self.target());
                self.run(&[
                    "new-window",
                    "-d",
                    "-P",
                    "-F",
                    fmt,
                    "-t",
                    &at,
                    "-n",
                    label,
                    "-c",
                    cwd,
                ])
                .await?
            }
            // Said in words to whoever opens a window while the unit has no server.
            Err(e) if e.is::<NotTaken>() => {
                return Err(match self.away().await {
                    Some((name, away)) => {
                        let why = crate::service_unit::words(&name, away);
                        NotTaken(format!("{why} ({e:#})")).into()
                    }
                    None => e,
                });
            }
            Err(e) => return Err(e),
        };
        let made = made.trim();
        let mut f = made.split(' ');
        let (Some(win), Some(pane), Some(server)) = (f.next(), f.next(), f.next()) else {
            bail!("tmux new-window answered {made:?}");
        };
        // Known before the next poll, so `holds` counts this agent in a pane at once.
        if let Ok(pid) = server.parse() {
            self.server.store(pid, Ordering::Relaxed);
        }
        // The server outlives its last session: a new one would start its pane ids at `%0`
        // again, and the poll would take a new pane for the one that just closed.
        if let Err(e) = self.run(&["set-option", "-s", "exit-empty", "off"]).await {
            eprintln!("agent-fleet host: tmux: exit-empty off: {e:#}");
        }
        // From here a window exists: a failure is no longer `NotTaken`.
        if let Err(e) = self
            .run(&["set-option", "-w", "-t", win, OPT_FLEET, "1"])
            .await
        {
            // Unmarked, no close would ever take it: it goes now.
            self.discard(win).await;
            return Err(acted(e));
        }
        Ok(json!({
            "root_pane": { "pane_id": pane },
            "workspace": { "workspace_id": win, "worktree": { "checkout_path": cwd } },
        }))
    }

    /// Takes back the tree and branch `worktree_create_in` made: best effort, logged.
    async fn unmake(&self, checkout: &Path, tree: &str, branch: &str) {
        for args in [
            &["worktree", "remove", "--force", tree][..],
            &["branch", "-D", branch][..],
        ] {
            if let Err(e) = crate::git::text(checkout, args).await {
                eprintln!("agent-fleet host: tmux: undo worktree {tree}: {e:#}");
            }
        }
    }

    /// `worktree.create` with its tree at `<root>/<repo>/<branch, / as ->`, herdr's layout.
    /// git makes the tree and its branch first. When its window then fails to open or to be
    /// marked as the tree's, the window, the tree and the branch all go.
    pub(crate) async fn worktree_create_in(&self, root: &Path, p: &Value) -> Result<Value> {
        let s = |k: &str| p[k].as_str().unwrap_or_default();
        let (checkout, branch) = (Path::new(s("cwd")), s("branch"));
        let repo = checkout
            .file_name()
            .map_or("repo".into(), |r| r.to_string_lossy().into_owned());
        // A handoff names its own path (#779), as herdr's `path` does.
        let path = p["path"]
            .as_str()
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|| root.join(repo).join(branch.replace('/', "-")));
        let tree = path.to_string_lossy().into_owned();
        std::fs::create_dir_all(root).with_context(|| format!("create {}", root.display()))?;
        let base = Some(s("base")).filter(|b| !b.is_empty()).unwrap_or("HEAD");
        crate::git::text(checkout, &["worktree", "add", &tree, "-b", branch, base]).await?;
        let tree = crate::scan::real(&tree);
        let mut res = match self.window_in(&tree, s("label")).await {
            Ok(res) => res,
            Err(e) => {
                self.unmake(checkout, &tree, branch).await;
                return Err(acted(e));
            }
        };
        // Only a tree the fleet made here is one `worktree.remove` may remove.
        let win = res["workspace"]["workspace_id"]
            .as_str()
            .unwrap_or_default()
            .to_string();
        if let Err(e) = self
            .run(&["set-option", "-w", "-t", &win, OPT_WORKTREE, &tree])
            .await
        {
            self.discard(&win).await;
            self.unmake(checkout, &tree, branch).await;
            return Err(acted(e));
        }
        res["worktree"] = json!({ "path": tree });
        Ok(res)
    }

    /// The matched id and worktree of window `win` (empty when it has none), when the fleet
    /// made it
    /// (`@fleet`); one the fleet did not make is refused, and one the session has not is
    /// `workspace_not_found`. From the session's own list: tmux answers a `-t` at a gone window
    /// with nothing, not an error.
    async fn fleet_window(&self, win: &str) -> Result<(String, String)> {
        let fmt = format!(
            "#{{window_id}}{SEP}#{{window_name}}{SEP}#{{{OPT_FLEET}}}{SEP}#{{{OPT_WORKTREE}}}"
        );
        let list = match self
            .run(&["list-windows", "-t", &self.target(), "-F", &fmt])
            .await
        {
            Ok(l) => l,
            Err(e) if crate::mux::mux_gone(&e, &["session_not_found"]) => String::new(),
            Err(e) => return Err(e),
        };
        // The id, or the window's name: a spawn cut off before its pane was named still has
        // its window under the spawn's label, and a restarted host holds nothing else (#729).
        let mut hits: Vec<Vec<&str>> = Vec::new();
        for line in list.lines().filter(|l| l.starts_with('@')) {
            let f: Vec<&str> = line.splitn(4, SEP).collect();
            let [id, name, ..] = f[..] else {
                return Err(unreadable(line));
            };
            if id == win || name == win {
                hits.push(f);
            }
        }
        // Two windows of one exact name: which one a close would kill is a guess, and a
        // close that guesses is one that can kill the wrong agent's. Refuse instead (#729).
        if hits.len() > 1 {
            return Err(NotTaken(format!(
                "ambiguous_workspace: {hits_len} windows answer to {win:?}",
                hits_len = hits.len()
            ))
            .into());
        }
        let Some(w) = hits.into_iter().next() else {
            return Err(NotTaken(format!("workspace_not_found: no tmux window {win:?}")).into());
        };
        if w.get(2) != Some(&"1") {
            return Err(NotTaken(format!("pane_refused: {win} is not a fleet window")).into());
        }
        // The id, not the caller's target: a name matched here kills by the id, so a bare
        // label can never resolve in another session or fnmatch a longer name (#729).
        Ok((
            w[0].to_string(),
            w.get(3).copied().unwrap_or_default().to_string(),
        ))
    }

    /// Polls `target` until it holds an agent whose state is one of `until`, or `ms` pass.
    async fn wait_state(&self, target: &str, until: &Value, ms: u64) -> Result<()> {
        let until: Vec<&str> = until
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .collect();
        let deadline = tokio::time::Instant::now() + Duration::from_millis(ms);
        loop {
            let last = match self.pane(target).await {
                Ok((_, p)) if p.kind.is_some() && until.contains(&p.status) => return Ok(()),
                Ok((_, p)) => anyhow::anyhow!("{target} is {}", p.status),
                Err(e) => e,
            };
            if tokio::time::Instant::now() >= deadline {
                return Err(last.context(format!("timeout: not {until:?} after {ms} ms")));
            }
            tokio::time::sleep(WAIT_POLL).await;
        }
    }

    /// After a prompt: samples `pane`'s screen alone, whose agent was read before the typing,
    /// and answers the state of `until` it saw. A full read of a pane walks the process table,
    /// which takes seconds on a busy host: a short turn passes between two of them, and the
    /// ring that started it is typed again (#1760). A screen that cannot be read is `unknown`.
    async fn watch_screen(
        &self,
        pane: &str,
        kind: &str,
        until: &Value,
        ms: u64,
    ) -> Result<&'static str> {
        let until: Vec<&str> = until
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .collect();
        let deadline = tokio::time::Instant::now() + Duration::from_millis(ms);
        loop {
            let seen = match self.screen(pane).await {
                Ok(screen) => screen_status(kind, &screen),
                Err(_) => "unknown",
            };
            if until.contains(&seen) {
                // The screen alone does not say whose it is: the pane must still hold the
                // program that was typed to.
                let (_, now) = self.pane(pane).await?;
                if now.kind.as_deref() != Some(kind) {
                    anyhow::bail!("{pane} no longer runs {kind}");
                }
                return Ok(seen);
            }
            if tokio::time::Instant::now() >= deadline {
                anyhow::bail!("timeout: not {until:?} after {ms} ms: {pane} is {seen}");
            }
            tokio::time::sleep(WAIT_POLL).await;
        }
    }

    /// herdr's agent record of a pane: its workspace is its window.
    fn info(r: &Row, p: &Pane) -> Value {
        json!({
            "pane_id": r.id,
            "name": p.name,
            "agent": p.kind,
            "agent_status": p.status,
            "cwd": p.cwd,
            "workspace_id": r.window,
        })
    }

    /// One herdr method, answered by tmux.
    pub async fn call(&self, method: &str, p: Value) -> Result<Value> {
        let s = |k: &str| p[k].as_str().unwrap_or_default().to_string();
        match method {
            "ping" => {
                self.run(&["-V"]).await?;
                Ok(json!({ "protocol": crate::mux::HERDR_PROTOCOL }))
            }
            "agent.list" => {
                let agents: Vec<Value> = self
                    .panes()
                    .await?
                    .iter()
                    .filter(|(_, p)| p.kind.is_some() || p.name.is_some())
                    .map(|(r, p)| Self::info(r, p))
                    .collect();
                Ok(json!({ "agents": agents }))
            }
            "agent.get" => {
                let (r, pane) = self.pane(&s("target")).await?;
                Ok(json!({ "agent": Self::info(&r, &pane) }))
            }
            "agent.rename" => {
                // The pane keeps its id, so the host's record of it stays (#711); the window a
                // person attaching sees is named after the agent, as a spawn named it.
                let (r, _) = self.pane(&s("target")).await?;
                self.run(&["set-option", "-p", "-t", &r.id, OPT_NAME, &s("name")])
                    .await?;
                let old = self
                    .run(&["display-message", "-p", "-t", &r.window, "#{window_name}"])
                    .await
                    .map_err(acted)?;
                let window = window_renamed(old.trim(), &s("name"));
                self.run(&["rename-window", "-t", &r.window, &window])
                    .await
                    .map_err(acted)?;
                Ok(json!({}))
            }
            "pane.process_info" => {
                let (r, _) = self.pane(&s("pane_id")).await?;
                Ok(json!({ "process_info": { "shell_pid": r.pid, "window_id": r.window } }))
            }
            // herdr lists its workspaces with their labels; here the window of a pane has one.
            "pane.window_name" => {
                let (r, _) = self.pane(&s("pane_id")).await?;
                let name = self
                    .run(&["display-message", "-p", "-t", &r.window, "#{window_name}"])
                    .await?;
                Ok(json!({ "window_name": name.trim() }))
            }
            "workspace.create" => self.window_in(&s("cwd"), &s("label")).await,
            "worktree.create" => {
                let root = crate::scan::herdr_worktrees()
                    .context("no worktree directory (herdr's) for tmux worktrees")?;
                self.worktree_create_in(&root, &p).await
            }
            // tmux ends its server with its last window again, at once when it has none.
            "server.end_when_empty" => {
                self.run(&["set-option", "-s", "exit-empty", "on"]).await?;
                Ok(json!({}))
            }
            "server.pid" => {
                let pid = self.run(&["display-message", "-p", "#{pid}"]).await?;
                Ok(json!({ "pid": pid.trim().parse::<u32>()? }))
            }
            // The windows the fleet opened that are still there, and the server's own socket.
            "server.fleet_windows" => {
                let fmt = format!("#{{{OPT_FLEET}}}{SEP}#{{window_id}}{SEP}#{{socket_path}}");
                let list = self.run(&["list-windows", "-a", "-F", &fmt]).await?;
                let ours: Vec<Value> = list
                    .lines()
                    .filter_map(|l| l.strip_prefix("1")?.strip_prefix(SEP)?.split_once(SEP))
                    .map(|(window, socket)| json!({ "window": window, "socket": socket }))
                    .collect();
                Ok(json!({ "windows": ours }))
            }
            "pane.send_input" => {
                let (pane, text) = (s("pane_id"), s("text"));
                // Checked before anything is typed.
                let keys: Vec<String> = p["keys"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .map(|k| key_name(k.as_str().unwrap_or_default()))
                    .collect::<Result<_>>()?;
                self.type_text(&pane, &text).await?;
                if !keys.is_empty() {
                    let mut args = vec!["send-keys", "-t", pane.as_str()];
                    args.extend(keys.iter().map(String::as_str));
                    let sent = self.run(&args).await;
                    // Text typed: from here a failure is not `NotTaken`.
                    if text.is_empty() {
                        sent?;
                    } else {
                        sent.map_err(acted)?;
                    }
                }
                Ok(json!({}))
            }
            "pane.send_keys" => {
                self.send_keys(&s("pane_id"), &p["keys"]).await?;
                Ok(json!({}))
            }
            "agent.send_keys" => {
                let (r, _) = self.pane(&s("target")).await?;
                self.send_keys(&r.id, &p["keys"]).await?;
                Ok(json!({}))
            }
            "pane.wait_for_output" => {
                let (pane, marker) = (
                    s("pane_id"),
                    p["match"]["value"].as_str().unwrap_or_default(),
                );
                let ms = p["timeout_ms"].as_u64().unwrap_or(2_000);
                let deadline = tokio::time::Instant::now() + Duration::from_millis(ms);
                loop {
                    if self.screen(&pane).await?.contains(marker) {
                        return Ok(json!({}));
                    }
                    if tokio::time::Instant::now() >= deadline {
                        bail!("timeout: {marker:?} not in {pane} after {ms} ms");
                    }
                    tokio::time::sleep(WAIT_POLL).await;
                }
            }
            "pane.read" => {
                let pane = s("pane_id");
                // herdr's name for what has scrolled too, each line whole.
                let text = match p["source"] == "recent_unwrapped" {
                    true => {
                        let args = ["capture-pane", "-p", "-J", "-S", "-200", "-t", &pane];
                        self.run(&args).await?
                    }
                    false => self.screen(&pane).await?,
                };
                Ok(json!({ "read": { "text": text } }))
            }
            "agent.read" => {
                let (r, _) = self.pane(&s("target")).await?;
                // With `-e` the styles stay: they alone tell a suggestion from typed text.
                let text = match p["format"] == "ansi" {
                    true => self.run(&["capture-pane", "-p", "-e", "-t", &r.id]).await?,
                    false => self.screen(&r.id).await?,
                };
                Ok(json!({ "read": { "text": text } }))
            }
            "agent.start" => {
                let kind = s("kind");
                let program = Path::new(&kind)
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default();
                // Any other one would show `unknown` for good, and the spawn's wait for it to go
                // idle could never end.
                let readable: Vec<&str> = crate::program::screen::readable().collect();
                if !readable.contains(&program.as_str()) {
                    return Err(NotTaken(format!(
                        "unsupported_program: tmux cannot tell {program}'s state from its screen (only {}); run it on herdr or Orca",
                        readable.join(", ")
                    ))
                    .into());
                }
                let (r, pane) = self.pane(&s("pane_id")).await?;
                if pane.kind.is_some() || !SHELLS.contains(&r.command.as_str()) {
                    return Err(
                        NotTaken(format!("agent_pane_busy: {} runs {}", r.id, r.command)).into(),
                    );
                }
                self.run(&["set-option", "-p", "-t", &r.id, OPT_NAME, &s("name")])
                    .await?;
                let line = std::iter::once(kind)
                    .chain(
                        p["args"]
                            .as_array()
                            .into_iter()
                            .flatten()
                            .filter_map(Value::as_str)
                            .map(str::to_string),
                    )
                    .map(|a| crate::cmdline::sh_quote(&a))
                    .collect::<Vec<_>>()
                    .join(" ");
                self.type_text(&r.id, &line).await?;
                // Typed: from here a failure is not `NotTaken`.
                self.run(&["send-keys", "-t", &r.id, "Enter"])
                    .await
                    .map_err(acted)?;
                let ms = p["timeout_ms"].as_u64().unwrap_or(120_000);
                let deadline = tokio::time::Instant::now() + Duration::from_millis(ms);
                loop {
                    let (r, now) = self.pane(&r.id).await.map_err(acted)?;
                    if now.kind.is_some() {
                        return Ok(json!({ "agent": Self::info(&r, &now) }));
                    }
                    if tokio::time::Instant::now() >= deadline {
                        bail!("timeout: no agent came up in {} after {ms} ms", r.id);
                    }
                    tokio::time::sleep(WAIT_POLL).await;
                }
            }
            "agent.wait" => {
                let ms = p["timeout_ms"].as_u64().unwrap_or(30_000);
                self.wait_state(&s("target"), &p["until"], ms).await?;
                Ok(json!({}))
            }
            "agent.prompt" => {
                let (r, before) = self.pane(&s("target")).await?;
                agent_runs(r.pid).await?;
                self.type_text(&r.id, &s("text")).await?;
                // Typed: a failure from here on is not `NotTaken`, or a ring is typed twice.
                self.run(&["send-keys", "-t", &r.id, "Enter"])
                    .await
                    .map_err(acted)?;
                if p["wait"].is_object() {
                    let ms = p["wait"]["timeout_ms"].as_u64().unwrap_or(30_000);
                    let until = &p["wait"]["until"];
                    match &before.kind {
                        Some(kind) => {
                            let saw = self.watch_screen(&r.id, kind, until, ms).await;
                            // `saw_state`: what this call saw itself, for a turn too short
                            // for the poller to see (#1760).
                            return Ok(json!({ "saw_state": saw.map_err(acted)? }));
                        }
                        None => self.wait_state(&r.id, until, ms).await.map_err(acted)?,
                    }
                }
                Ok(json!({}))
            }
            "pane.close" => {
                let pane = s("pane_id");
                // The session's own list: tmux answers some `-t` at a gone pane with nothing.
                let Some(r) = self.rows().await?.into_iter().find(|r| r.id == pane) else {
                    return Err(NotTaken(format!("pane_not_found: no tmux pane {pane:?}")).into());
                };
                self.fleet_window(&r.window).await?;
                self.run(&["kill-pane", "-t", &pane]).await?;
                Ok(json!({}))
            }
            // Every pane of one window of the fleet's, for a close that asks of each (#2851).
            "workspace.panes" => {
                let (id, _) = self.fleet_window(&s("workspace_id")).await?;
                let list = self
                    .run(&["list-panes", "-t", &id, "-F", "#{pane_id}"])
                    .await?;
                let panes: Vec<Value> = list.lines().map(|p| json!({ "pane_id": p })).collect();
                Ok(json!({ "panes": panes }))
            }
            "workspace.close" => {
                let win = s("workspace_id");
                let (id, _) = self.fleet_window(&win).await?;
                self.run(&["kill-window", "-t", &id]).await?;
                Ok(json!({}))
            }
            "worktree.remove" => {
                let win = s("workspace_id");
                let (id, tree) = self.fleet_window(&win).await?;
                if tree.is_empty() {
                    return Err(NotTaken(format!(
                        "invalid_target: {win} holds no worktree the fleet made here"
                    ))
                    .into());
                }
                match self.run(&["kill-window", "-t", &id]).await {
                    // Gone meanwhile: the tree is what is left to remove.
                    Err(e) if !crate::mux::mux_gone(&e, &["workspace_not_found"]) => {
                        return Err(e);
                    }
                    _ => {}
                }
                // The window is closed: from here a failure is not `NotTaken`.
                let main = crate::mux::main_checkout(&tree).await.map_err(acted)?;
                let mut args = vec!["worktree", "remove"];
                if p["force"] == json!(true) {
                    args.push("--force");
                }
                args.push(&tree);
                crate::git::text(Path::new(&main), &args)
                    .await
                    .map_err(acted)?;
                Ok(json!({}))
            }
            other => {
                Err(NotTaken(format!("unknown_method: {other} has no tmux equivalent")).into())
            }
        }
    }

    /// herdr's `events.subscribe`, from the shared poller.
    pub async fn subscribe(self: &Arc<Self>, subs: &Value) -> Result<Feed> {
        let me = self.clone();
        Ok(crate::mux::feed(
            &self.feed,
            self.poll().await?,
            subs,
            move || {
                let me = me.clone();
                async move { me.poll().await }
            },
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mux::NotTaken;
    use serde_json::json;
    use std::time::Duration;

    /// Yes only for an agent under the pane: not for another program there, not for an agent
    /// under another pane, not for one that is gone.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn a_remembered_agent_counts_only_while_it_runs_under_the_pane() {
        let dir = tempfile::tempdir().unwrap();
        // A link, not a copy: nothing written here is executed.
        let claude = dir.path().join("claude");
        std::os::unix::fs::symlink("/bin/bash", &claude).unwrap();
        // Each waits on its stdin, which closes with the test.
        let start = |program: &std::path::Path| {
            std::process::Command::new(program)
                .args(["-c", "read -r line"])
                .stdin(std::process::Stdio::piped())
                .spawn()
                .unwrap()
        };
        let mut agent = start(&claude);
        let mut plain = start(std::path::Path::new("/bin/bash"));
        crate::wait_named(agent.id(), "claude");
        crate::wait_named(plain.id(), "bash");
        let me = std::process::id();
        assert!(still_under(me, agent.id()));
        assert!(
            still_under(agent.id(), agent.id()),
            "the pane's own process"
        );
        assert!(!still_under(plain.id(), agent.id()), "another pane");
        assert!(!still_under(me, plain.id()), "no agent program");
        assert!(!still_under(me, 0), "none remembered");
        agent.kill().unwrap();
        // Not reaped: a zombie once the signal has landed.
        crate::wait_gone(agent.id());
        assert!(!still_under(me, agent.id()), "exited and not yet reaped");
        agent.wait().unwrap();
        assert!(!still_under(me, agent.id()), "gone");
        plain.kill().unwrap();
        plain.wait().unwrap();
    }

    #[test]
    fn a_server_is_known_by_a_pid_and_a_start_time_only() {
        assert_eq!(server_id("41 1700000000\n").unwrap(), "41 1700000000");
        for out in ["", "\n", "41", "41 then", "41 17 3"] {
            assert!(server_id(out).is_err(), "{out:?}");
        }
    }

    #[test]
    fn a_list_panes_line_is_a_row_and_a_short_one_none() {
        let r =
            Row::parse("%3|~|@2|~|4242|~|zsh|~|0|~|77|~|w-1|~|/trees/w 1|~|with a tab").unwrap();
        assert_eq!(
            (r.id.as_str(), r.window.as_str(), r.pid, r.server),
            ("%3", "@2", 4242, 77)
        );
        assert_eq!((r.command.as_str(), r.dead), ("zsh", false));
        assert_eq!(r.name.as_deref(), Some("w-1"));
        assert_eq!(
            r.cwd, "/trees/w 1|~|with a tab",
            "only the path, last, may hold a tab"
        );
        let unnamed = Row::parse("%4|~|@2|~|1|~|claude|~|1|~|77|~||~|/").unwrap();
        assert_eq!(unnamed.name, None, "no @fleet_name: no fleet name");
        assert!(unnamed.dead);
        assert!(Row::parse("%4|~|@2|~|not-a-pid|~|zsh|~|0|~|77|~||~|/").is_none());
        assert!(Row::parse("%4|~|@2").is_none());
    }

    #[test]
    fn an_argument_ending_in_a_semicolon_keeps_it_and_the_hosts_pane_env_is_dropped() {
        assert_eq!(arg("true k9;"), "true k9\\;");
        assert_eq!(arg("x\\;"), "x\\\\;", "a typed `\\;` stays `\\;`");
        assert_eq!(arg("a;b"), "a;b", "only a last `;` ends a tmux command");
        let keys = [
            "HERDR_PANE_ID",
            "HERDR_SESSION",
            "TMUX",
            "TMUX_PANE",
            "PATH",
            "TMUXX",
        ];
        assert_eq!(
            scrubbed(keys.iter().map(OsString::from)),
            ["HERDR_PANE_ID", "HERDR_SESSION", "TMUX", "TMUX_PANE"].map(OsString::from)
        );
    }

    #[tokio::test]
    async fn a_session_tmux_cannot_target_an_unmapped_method_and_an_unreadable_program_are_refused()
    {
        for bad in ["team.x", "a:b", ""] {
            assert!(Tmux::new("i", bad).is_err(), "{bad:?}");
        }
        // No server is ever started for these: refused before tmux is asked.
        let t = Tmux::new(&format!("t{}-none", std::process::id()), "s").unwrap();
        let e = t.call("worktree.list", json!({})).await.unwrap_err();
        assert!(format!("{e:#}").contains("unknown_method"), "{e:#}");
        assert!(e.downcast_ref::<NotTaken>().is_some());
        for kind in ["gemini", "/opt/bin/aider"] {
            let e = t
                .call(
                    "agent.start",
                    json!({ "pane_id": "%1", "name": "w", "kind": kind }),
                )
                .await
                .unwrap_err();
            assert!(format!("{e:#}").contains("unsupported_program"), "{e:#}");
            assert!(e.downcast_ref::<NotTaken>().is_some(), "nothing was typed");
        }
    }

    #[test]
    fn herdr_key_names_are_tmuxs_and_an_unknown_one_is_refused() {
        for (from, want) in [
            ("enter", "Enter"),
            ("escape", "Escape"),
            ("esc", "Escape"),
            ("ctrl+c", "C-c"),
            ("ctrl+u", "C-u"),
            ("tab", "Tab"),
            ("backspace", "BSpace"),
        ] {
            assert_eq!(key_name(from).unwrap(), want, "{from}");
        }
        let e = key_name("f13").unwrap_err();
        assert!(format!("{e:#}").contains("invalid_key"), "{e:#}");
        assert!(e.downcast_ref::<NotTaken>().is_some(), "nothing was typed");
    }

    #[test]
    fn a_missing_target_is_a_not_taken_gone_and_any_other_failure_is_not() {
        let gone = |target: &str, err: &str| {
            let e = refusal("kill-pane", target, err);
            assert!(e.downcast_ref::<NotTaken>().is_some(), "{e:#}");
            format!("{e:#}")
        };
        assert!(gone("%3", "can't find pane: %3").contains("pane_not_found"));
        // No server: killed, or never started.
        assert!(gone("%3", "no server running on /tmp/tmux-1/x").contains("pane_not_found"));
        // A call that races that exit (seen on CI, list-panes right after the last window closed).
        assert!(gone("=s", "server exited unexpectedly").contains("session_not_found"));
        assert!(gone("=s", "no current target").contains("session_not_found"));
        assert!(gone("@2", "can't find window: @2").contains("workspace_not_found"));
        assert!(gone("=s", "can't find session: s").contains("session_not_found"));
        // tmux's other wording, on set-option at a gone target.
        assert!(gone("%3", "no such pane: %3").contains("pane_not_found"));
        assert!(gone("@2", "no such window: @2").contains("workspace_not_found"));
        assert!(
            gone(
                "=s",
                "error connecting to /tmp/tmux-1/x (No such file or directory)"
            )
            .contains("session_not_found")
        );
        // A socket tmux cannot use is a broken setup, never "all panes gone".
        for err in [
            "error connecting to /tmp/tmux-1/x (File name too long)",
            "error connecting to /tmp/tmux-1/x (Socket operation on non-socket)",
        ] {
            let e = refusal("list-panes", "=s", err);
            assert!(e.downcast_ref::<NotTaken>().is_none(), "{e:#}");
        }
        assert!(!server_gone("lost server"), "stays a failed look");
        let e = refusal("send-keys", "%3", "lost server");
        assert!(e.downcast_ref::<NotTaken>().is_none(), "{e:#}");
        assert!(!crate::mux::mux_gone(&e, &["pane_not_found"]));
    }

    #[test]
    fn tmux_runs_in_the_root_so_its_server_never_sits_in_a_tree() {
        let t = Tmux::new("i", "s").unwrap();
        let cmd = t.command(&["list-panes"]);
        assert_eq!(cmd.as_std().get_current_dir(), Some(Path::new("/")));
    }

    #[tokio::test]
    async fn a_window_asked_for_with_the_unit_down_is_refused_in_words() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("unit");
        std::fs::write(&file, crate::service_unit::MARK).unwrap();
        let instance = format!("t{}-words", std::process::id());
        let t = Tmux::new(&instance, "s").unwrap();
        let t = t.under_unit(&file, crate::service_unit::Away::Down);
        let asked = json!({ "cwd": "/", "label": "x" });
        let e = t.call("workspace.create", asked).await.unwrap_err();
        assert!(e.is::<NotTaken>(), "{e:#}");
        assert!(format!("{e:#}").contains("unit is not running"), "{e:#}");
    }

    #[test]
    fn under_a_unit_setup_wrote_no_command_starts_a_server() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("unit");
        let no_start = || {
            let t = Tmux::new("i", "s").unwrap();
            let t = t.under_unit(&file, crate::service_unit::Away::OnItsWay);
            let cmd = t.command(&["new-session"]);
            cmd.as_std().get_args().any(|a| a == "-N")
        };
        assert!(!no_start(), "no unit");
        std::fs::write(&file, "a unit made by hand\n").unwrap();
        assert!(!no_start(), "not setup's");
        std::fs::write(&file, format!("{}\n[Unit]\n", crate::service_unit::MARK)).unwrap();
        assert!(no_start());
    }

    /// A scratch host has the instance's name and a tmux of its own: the unit is not its own.
    #[tokio::test]
    async fn a_scratch_port_leaves_the_unit_alone() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("unit");
        std::fs::write(&file, crate::service_unit::MARK).unwrap();
        let instance = format!("t{}-scratch", std::process::id());
        let t = Tmux::new(&instance, "s").unwrap();
        let t = t.under_unit(&file, crate::service_unit::Away::Down);
        let port = crate::mux::Mux::Tmux(std::sync::Arc::new(t)).without_units();
        let crate::mux::Mux::Tmux(t) = &port else {
            panic!("tmux");
        };
        let cmd = t.command(&["new-session"]);
        assert!(!cmd.as_std().get_args().any(|a| a == "-N"));
        let port = port.with_seat(dir.path(), "s", "i");
        assert_eq!(port.server_away().await, None);
        assert_eq!(port.start_skipped_unit().await, None);
    }

    #[test]
    fn a_renamed_window_keeps_its_issue() {
        assert_eq!(window_renamed("w-1 #718", "w-9"), "w-9 #718");
        assert_eq!(window_renamed("w-1", "w-9"), "w-9");
        // Only a spawn's ` #<number>` tail is the issue.
        assert_eq!(window_renamed("w-1 #x", "w-9"), "w-9");
        assert_eq!(window_renamed("w-1 #", "w-9"), "w-9");
    }

    #[test]
    fn the_screen_says_working_idle_blocked_or_nothing() {
        let boxed = "────────────────────\n❯ \n────────────────────\n";
        assert_eq!(screen_status("claude", boxed), "idle");
        let busy = format!("✻ Thinking… (3s · esc to interrupt)\n{boxed}");
        assert_eq!(screen_status("claude", &busy), "working");
        assert_eq!(screen_status("claude", "$ "), "unknown");
        // A program with its own classifier gets its verdict (`Program::screen`).
        assert_eq!(screen_status("codex", "› \n"), "idle");
        assert_eq!(screen_status("agy", "anything"), "unknown");
        let rule = "─".repeat(60);
        let agy = |input: &str, foot: &str| format!("out\n{rule}\n{input}\n{rule}\n{foot}\n");
        assert_eq!(screen_status("agy", &agy(">", "? for shortcuts")), "idle");
        assert_eq!(screen_status("agy", &agy(">", "esc to cancel")), "working");
        assert_eq!(
            screen_status("agy", &agy("> typed", "? for shortcuts")),
            "unknown"
        );
        let devin = format!("{rule}\n❭ Ask Devin to build features\n{rule}\nfoot\n");
        assert_eq!(screen_status("devin", &devin), "idle");
        let busy = format!(
            "⠈⠃ Thinking (esc twice to interrupt)\n{rule}\n❭ Guide Devin while it works\n{rule}\n"
        );
        assert_eq!(screen_status("devin", &busy), "working");
    }

    #[test]
    fn the_agent_is_the_shallowest_agent_program_under_the_pane() {
        let t = crate::kill::parse_ps(
            "10 1 zsh\n11 10 claude\n12 11 codex\n20 1 zsh\n21 20 node\n22 21 /x/devin\n30 1 claude\n",
        );
        assert_eq!(agent_in(&t, 10), Some("claude"), "not its codex child");
        assert_eq!(agent_in(&t, 20), Some("devin"));
        assert_eq!(agent_in(&t, 99), None);
        let cursor = crate::kill::parse_ps("50 1 zsh\n51 50 cursor-agent\n");
        assert_eq!(agent_in(&cursor, 50), Some("cursor"));
        let shell = crate::kill::parse_ps("40 1 zsh\n41 40 sleep\n");
        assert_eq!(agent_in(&shell, 40), None);
    }

    /// A tmux server of the test's own (`-L`, never the default one), killed on drop — on a
    /// panic too — so no run leaves a server behind (#550's review).
    struct Server {
        tmux: std::sync::Arc<Tmux>,
        /// Ends the server also when no `drop` runs.
        _watch: crate::test_watch::Watch,
    }

    impl Server {
        fn start() -> Option<Server> {
            if std::process::Command::new("tmux")
                .arg("-V")
                .output()
                .is_err()
            {
                // The Linux CI job installs tmux and sets this: there a missing one fails, never a
                // silent skip. macOS CI has no tmux (Homebrew builds it from source on Intel).
                assert!(
                    std::env::var_os("AGENT_FLEET_REQUIRE_TMUX").is_none(),
                    "tmux is missing under AGENT_FLEET_REQUIRE_TMUX: the live tmux tests would not run"
                );
                eprintln!("tmux unavailable: skipped");
                return None;
            }
            // The counter keeps two tests of one run apart: a clock can give both the same value
            // (macOS counts whole microseconds), and the first to end kills the server they share.
            static NEXT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
            let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let inst = format!("t{}-{}-{n}", std::process::id(), rand_suffix());
            let tmux = std::sync::Arc::new(Tmux::new(&inst, "fleet").unwrap());
            let watch = crate::test_watch::Watch::new();
            watch.tmux_named(&tmux.socket);
            Some(Server {
                tmux,
                _watch: watch,
            })
        }

        fn tmux(&self, args: &[&str]) -> String {
            let out = std::process::Command::new("tmux")
                .args(["-L", &self.tmux.socket, "-f", "/dev/null"])
                .args(args)
                .output()
                .unwrap();
            String::from_utf8_lossy(&out.stdout).into_owned()
        }
    }

    impl Drop for Server {
        fn drop(&mut self) {
            let tmux = |args: &[&str]| {
                std::process::Command::new("tmux")
                    .args(["-L", &self.tmux.socket])
                    .args(args)
                    .output()
            };
            let _ = tmux(&["kill-server"]);
            // tmux leaves its socket file behind on macOS, even when the server exited by
            // itself: it goes too. tmux's own path for `-L` (tmux(1), `-L`).
            let dir = std::env::var("TMUX_TMPDIR").unwrap_or_else(|_| "/tmp".into());
            // SAFETY: getuid only reads the process's uid.
            let uid = unsafe { libc::getuid() };
            let _ = std::fs::remove_file(format!("{dir}/tmux-{uid}/{}", self.tmux.socket));
        }
    }

    fn rand_suffix() -> u32 {
        use std::time::{SystemTime, UNIX_EPOCH};
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .subsec_nanos()
    }

    /// A copy of `bash` named `claude`: `comm` takes its name, so the pane's process tree shows
    /// an agent program. `& wait` keeps it the pane's child.
    fn fake_claude(dir: &std::path::Path) -> String {
        let sh = std::process::Command::new("sh")
            .args(["-c", "command -v bash"])
            .output()
            .unwrap();
        let sh = String::from_utf8(sh.stdout).unwrap().trim().to_string();
        let fake = dir.join("claude");
        std::fs::copy(sh, &fake).unwrap();
        fake.to_string_lossy().into_owned()
    }

    /// A list asks for the arguments of no process, also with an `agent-fleet` one running.
    #[tokio::test]
    async fn a_list_of_panes_reads_no_process_arguments() {
        let Some(srv) = Server::start() else { return };
        srv.tmux(&["new-session", "-d", "-s", "fleet", "sleep 600"]);
        let dir = tempfile::tempdir().unwrap();
        let named = dir.path().join("agent-fleet");
        std::os::unix::fs::symlink("/bin/sleep", &named).unwrap();
        let mut child = std::process::Command::new(&named)
            .arg("600")
            .spawn()
            .unwrap();
        let seen = crate::kill::names().unwrap();
        let listed = srv.tmux.panes().await;
        child.kill().unwrap();
        child.wait().unwrap();
        assert_eq!(seen[&child.id()].name, "agent-fleet");
        assert!(!listed.unwrap().is_empty());
        assert_eq!(srv.tmux.args_read.load(Ordering::Relaxed), 0);
    }

    /// A pane that ends between the list and the process table is not one its agent left: that
    /// would take the agent down before its close, which then cleans nothing.
    #[tokio::test]
    async fn a_pane_that_ends_during_a_poll_is_gone_not_left_by_its_agent() {
        let Some(srv) = Server::start() else { return };
        let t = srv.tmux.clone();
        let dir = tempfile::tempdir().unwrap();
        let claude = format!("{} -c 'sleep 600 & wait'", fake_claude(dir.path()));
        srv.tmux(&["new-session", "-d", "-s", "fleet", "sleep 600"]);
        let pane = srv.tmux(&["new-window", "-d", "-P", "-F", "#{pane_id}", &claude]);
        let pane = pane.trim().to_string();
        t.after_rows.store(1000, Ordering::Relaxed);
        let reading = t.clone();
        let poll = tokio::spawn(async move { reading.poll().await });
        tokio::time::sleep(Duration::from_millis(300)).await;
        srv.tmux(&["kill-pane", "-t", &pane]);
        let panes = poll.await.unwrap().unwrap();
        assert!(!panes.contains_key(&pane), "it is gone");
        assert_eq!(panes.len(), 1, "the other pane stays");
    }

    /// #2851: the agent's program has ended and its shell is left: nothing is typed there.
    #[tokio::test]
    async fn a_prompt_for_a_pane_at_its_shell_types_nothing() {
        let Some(srv) = Server::start() else { return };
        srv.tmux(&["new-session", "-d", "-s", "fleet", "sleep 600"]);
        let pane = srv.tmux(&["new-window", "-d", "-P", "-F", "#{pane_id}", "exec /bin/sh"]);
        let pane = pane.trim().to_string();
        let e = srv
            .tmux
            .call(
                "agent.prompt",
                json!({ "target": pane, "text": "echo zz-shell" }),
            )
            .await
            .unwrap_err();
        assert!(e.downcast_ref::<NotTaken>().is_some(), "{e:#}");
        tokio::time::sleep(Duration::from_millis(500)).await;
        let screen = srv.tmux(&["capture-pane", "-p", "-t", &pane]);
        assert!(!screen.contains("zz-shell"), "typed into a shell: {screen}");
    }

    /// #729: two windows of one exact name — a close would have to guess which, so it is
    /// refused and both survive.
    #[tokio::test]
    async fn a_close_is_refused_when_two_windows_share_the_exact_name() {
        let Some(srv) = Server::start() else { return };
        let t = &srv.tmux;
        let dir = tempfile::tempdir().unwrap();
        let cwd = crate::scan::real(&dir.path().to_string_lossy());
        t.call("ping", json!({})).await.unwrap();
        for _ in 0..2 {
            t.call(
                "workspace.create",
                json!({ "cwd": cwd, "label": "dv-7 #7", "focus": false }),
            )
            .await
            .unwrap();
        }
        let e = t
            .call("workspace.close", json!({ "workspace_id": "dv-7 #7" }))
            .await
            .unwrap_err();
        assert!(format!("{e:?}").contains("ambiguous"), "{e:?}");
        let target = t.target();
        let left = t
            .run(&["list-windows", "-t", &target, "-F", "#{window_name}"])
            .await
            .unwrap();
        assert_eq!(
            left.lines().filter(|l| *l == "dv-7 #7").count(),
            2,
            "both survive the refused close: {left}"
        );
    }

    /// #729 must-fix 4: `dv-7 #3` is a prefix of `dv-7 #30`, and tmux's own `-t` resolution
    /// would fnmatch it — the close kills by the matched window's id, never the bare label.
    #[tokio::test]
    async fn a_close_by_name_kills_the_exact_window_not_a_prefix_match() {
        let Some(srv) = Server::start() else { return };
        let t = &srv.tmux;
        let dir = tempfile::tempdir().unwrap();
        let cwd = crate::scan::real(&dir.path().to_string_lossy());
        t.call("ping", json!({})).await.unwrap();
        for label in ["dv-7 #3", "dv-7 #30"] {
            t.call(
                "workspace.create",
                json!({ "cwd": cwd, "label": label, "focus": false }),
            )
            .await
            .unwrap();
        }
        t.call("workspace.close", json!({ "workspace_id": "dv-7 #3" }))
            .await
            .unwrap();
        let target = t.target();
        let left = t
            .run(&["list-windows", "-t", &target, "-F", "#{window_name}"])
            .await
            .unwrap();
        assert!(
            left.lines().any(|l| l == "dv-7 #30"),
            "the longer-named window survives: {left}"
        );
        assert!(
            !left.lines().any(|l| l == "dv-7 #3"),
            "the exact one is gone: {left}"
        );
    }

    /// #729: a spawn cut off before its pane was named leaves the window under the spawn's
    /// label, and the label is all a restarted host can name it by: the fleet-window lookup
    /// resolves the window name as well as the id.
    #[tokio::test]
    async fn a_fleet_window_is_found_by_its_name_as_well_as_its_id() {
        let Some(srv) = Server::start() else { return };
        let t = &srv.tmux;
        let dir = tempfile::tempdir().unwrap();
        let cwd = crate::scan::real(&dir.path().to_string_lossy());
        t.call("ping", json!({})).await.unwrap();
        let made = t
            .call(
                "workspace.create",
                json!({ "cwd": cwd, "label": "w-9 #3", "focus": false }),
            )
            .await
            .unwrap();
        let win = made["workspace"]["workspace_id"]
            .as_str()
            .unwrap()
            .to_string();
        // A second window, made the same way, closes by id as before; the first closes by the
        // label alone, which is all a restarted host knows (#729).
        let made2 = t
            .call(
                "workspace.create",
                json!({ "cwd": cwd, "label": "w-10 #4", "focus": false }),
            )
            .await
            .unwrap();
        let win2 = made2["workspace"]["workspace_id"]
            .as_str()
            .unwrap()
            .to_string();
        t.call("workspace.close", json!({ "workspace_id": win2 }))
            .await
            .unwrap();
        t.call("workspace.close", json!({ "workspace_id": "w-9 #3" }))
            .await
            .unwrap();
        assert_ne!(win, win2);
        // Both are gone afterwards; a second close is the not-found the protocol names.
        let e = t
            .call("workspace.close", json!({ "workspace_id": "w-9 #3" }))
            .await
            .unwrap_err();
        assert!(format!("{e:#}").contains("workspace_not_found"), "{e:#}");
    }

    #[tokio::test]
    async fn a_pane_is_made_typed_into_read_started_named_and_closed_only_when_the_fleets() {
        let Some(srv) = Server::start() else { return };
        let t = &srv.tmux;
        let dir = tempfile::tempdir().unwrap();
        let cwd = crate::scan::real(&dir.path().to_string_lossy());
        // No server yet: nothing listed, not an error.
        let none = t.call("agent.list", json!({})).await.unwrap();
        assert_eq!(none, json!({ "agents": [] }));
        t.call("ping", json!({})).await.unwrap();
        let made = t
            .call(
                "workspace.create",
                json!({ "cwd": cwd, "label": "w-1 #7", "focus": false }),
            )
            .await
            .unwrap();
        let pane = made["root_pane"]["pane_id"].as_str().unwrap().to_string();
        let win = made["workspace"]["workspace_id"]
            .as_str()
            .unwrap()
            .to_string();
        assert!(pane.starts_with('%') && win.starts_with('@'), "{made}");
        assert_eq!(made["workspace"]["worktree"]["checkout_path"], cwd.as_str());
        let info = t
            .call("pane.process_info", json!({ "pane_id": pane }))
            .await
            .unwrap();
        assert!(info["process_info"]["shell_pid"].as_u64().unwrap() > 1);
        // Typed text and keys reach the shell; its output is waited for and read.
        t.call(
            "pane.send_input",
            json!({ "pane_id": pane, "text": "printf '%s\\n' fleet-$((40 + 2))", "keys": ["enter"] }),
        )
        .await
        .unwrap();
        t.call(
            "pane.wait_for_output",
            json!({ "pane_id": pane, "match": { "type": "substring", "value": "fleet-42" },
                    "timeout_ms": 30_000 }),
        )
        .await
        .unwrap();
        let read = t
            .call("pane.read", json!({ "pane_id": pane }))
            .await
            .unwrap();
        assert!(
            read["read"]["text"].as_str().unwrap().contains("fleet-42"),
            "{read}"
        );
        // An unknown key is refused before the text is typed.
        let e = t
            .call(
                "pane.send_input",
                json!({ "pane_id": pane, "text": "zz-untyped", "keys": ["f13"] }),
            )
            .await
            .unwrap_err();
        assert!(e.downcast_ref::<NotTaken>().is_some(), "{e:#}");
        // A last `;` reaches the pane, as typed.
        t.call(
            "pane.send_input",
            json!({ "pane_id": pane, "text": "echo semi-$((1 + 1)) k9;", "keys": ["enter"] }),
        )
        .await
        .unwrap();
        t.call(
            "pane.wait_for_output",
            json!({ "pane_id": pane, "match": { "type": "substring", "value": "semi-2 k9" },
                    "timeout_ms": 30_000 }),
        )
        .await
        .unwrap();
        let read = t
            .call("pane.read", json!({ "pane_id": pane }))
            .await
            .unwrap();
        let text = read["read"]["text"].as_str().unwrap();
        assert!(text.contains("echo semi-$((1 + 1)) k9;"), "{text}");
        assert!(!text.contains("zz-untyped"), "{text}");
        // The host's herdr pane identity never reaches a pane.
        let env = srv.tmux(&["show-environment", "-g"]);
        assert!(!env.lines().any(|l| l.starts_with("HERDR_")), "{env}");
        // The fleet's own server holds the pane's shell.
        let shell = info["process_info"]["shell_pid"].as_u64().unwrap() as u32;
        assert!(t.holds(&crate::scan::Procs::read(), shell));
        // A second window goes into the session there is.
        let second = t
            .call(
                "workspace.create",
                json!({ "cwd": cwd, "label": "w-2", "focus": false }),
            )
            .await
            .unwrap();
        let win2 = second["workspace"]["workspace_id"].as_str().unwrap();
        assert!(win2.starts_with('@') && win2 != win, "{second}");
        t.call("workspace.close", json!({ "workspace_id": win2 }))
            .await
            .unwrap();
        // A multi-line text is one submission.
        t.call(
            "pane.send_input",
            json!({ "pane_id": pane, "text": "printf '%s\\n' \"a\nb\" | wc -l | tr -d ' ' | sed 's/^/lines-/'",
                    "keys": ["enter"] }),
        )
        .await
        .unwrap();
        t.call(
            "pane.wait_for_output",
            json!({ "pane_id": pane, "match": { "type": "substring", "value": "lines-2" },
                    "timeout_ms": 30_000 }),
        )
        .await
        .unwrap();
        // Presence: the subscription sees the agent start in the pane.
        let mut feed = t
            .subscribe(&json!([{ "type": "pane.agent_detected" }, { "type": "pane.closed" }]))
            .await
            .unwrap();
        let fake = fake_claude(dir.path());
        t.call(
            "agent.start",
            json!({ "pane_id": pane, "name": "w-1", "kind": fake,
                    "args": ["-c", "sleep 60 & wait"], "timeout_ms": 10_000 }),
        )
        .await
        .unwrap();
        let wait = Duration::from_secs(15);
        let ev: Value = serde_json::from_str(
            &tokio::time::timeout(wait, feed.next())
                .await
                .unwrap()
                .unwrap(),
        )
        .unwrap();
        assert_eq!(
            ev,
            json!({ "event": "pane_agent_detected", "data": { "pane_id": pane } })
        );
        let got = t
            .call("agent.get", json!({ "target": "w-1" }))
            .await
            .unwrap();
        assert_eq!(got["agent"]["pane_id"], pane.as_str());
        assert_eq!(got["agent"]["name"], "w-1");
        assert_eq!(got["agent"]["agent"], "claude");
        assert_eq!(got["agent"]["workspace_id"], win.as_str());
        assert!(crate::mux::running_agent(&got).is_some());
        // A prompt is typed with Enter; a wait failing after it is no `NotTaken`, or the ring
        // would be typed again.
        let e = t
            .call(
                "agent.prompt",
                json!({ "target": "w-1", "text": "zz-ring", "wait": { "until": ["idle"], "timeout_ms": 300 } }),
            )
            .await
            .unwrap_err();
        assert!(e.downcast_ref::<NotTaken>().is_none(), "{e:#}");
        t.call(
            "pane.wait_for_output",
            json!({ "pane_id": pane, "match": { "type": "substring", "value": "zz-ring" },
                    "timeout_ms": 30_000 }),
        )
        .await
        .unwrap();
        t.call(
            "agent.wait",
            json!({ "target": "w-1", "until": ["unknown"], "timeout_ms": 2_000 }),
        )
        .await
        .unwrap();
        // A busy pane refuses a second start before typing anything.
        let e = t
            .call(
                "agent.start",
                json!({ "pane_id": pane, "name": "w-2", "kind": fake, "args": ["-c", "true"], "timeout_ms": 1_000 }),
            )
            .await
            .unwrap_err();
        assert!(format!("{e:#}").contains("agent_pane_busy"), "{e:#}");
        assert!(e.downcast_ref::<NotTaken>().is_some());
        t.call("agent.rename", json!({ "target": pane, "name": "w-9" }))
            .await
            .unwrap();
        let listed = t.call("agent.list", json!({})).await.unwrap();
        assert_eq!(listed["agents"][0]["name"], "w-9", "{listed}");
        // The same pane, renamed in place: the host's record of `pane` holds (#711).
        assert_eq!(listed["agents"][0]["pane_id"], pane, "{listed}");
        let rows = t.rows().await.unwrap();
        let names = t
            .run(&[
                "display-message",
                "-p",
                "-t",
                &rows[0].window,
                "#{window_name}",
            ])
            .await
            .unwrap();
        // The window a person attaching sees: renamed, its spawn's issue kept (M6).
        assert_eq!(names.trim(), "w-9 #7");
        let e = t
            .call("agent.get", json!({ "target": "nobody" }))
            .await
            .unwrap_err();
        assert!(format!("{e:#}").contains("not_found"), "{e:#}");
        // ctrl+c stops the agent: the pane is back at its shell, its name kept (#402).
        t.call(
            "agent.send_keys",
            json!({ "target": "w-9", "keys": ["ctrl+c"] }),
        )
        .await
        .unwrap();
        let deadline = tokio::time::Instant::now() + wait;
        loop {
            let got = t
                .call("agent.get", json!({ "target": "w-9" }))
                .await
                .unwrap();
            if crate::mux::running_agent(&got).is_none() {
                break;
            }
            assert!(tokio::time::Instant::now() < deadline, "still {got}");
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        // A window the fleet did not make is never closed: the person's own.
        let own = srv.tmux(&[
            "new-window",
            "-d",
            "-P",
            "-F",
            "#{pane_id}",
            "-t",
            "=fleet:",
        ]);
        let own = own.trim();
        assert!(own.starts_with('%'), "{own:?}");
        let e = t
            .call("pane.close", json!({ "pane_id": own }))
            .await
            .unwrap_err();
        assert!(format!("{e:#}").contains("pane_refused"), "{e:#}");
        let own_win = srv.tmux(&["display-message", "-p", "-t", own, "#{window_id}"]);
        for (m, p) in [
            ("workspace.close", json!({ "workspace_id": own_win.trim() })),
            (
                "worktree.remove",
                json!({ "workspace_id": own_win.trim(), "force": true }),
            ),
        ] {
            let e = t.call(m, p).await.unwrap_err();
            assert!(format!("{e:#}").contains("pane_refused"), "{m}: {e:#}");
        }
        assert!(
            srv.tmux(&["list-panes", "-s", "-t", "=fleet", "-F", "#{pane_id}"])
                .contains(own)
        );
        t.call("pane.close", json!({ "pane_id": pane }))
            .await
            .unwrap();
        let ev: Value = serde_json::from_str(
            &tokio::time::timeout(wait, feed.next())
                .await
                .unwrap()
                .unwrap(),
        )
        .unwrap();
        assert_eq!(
            ev,
            json!({ "event": "pane_closed", "data": { "pane_id": pane } })
        );
        // Closed already: gone, which a close takes for done.
        let e = t
            .call("pane.close", json!({ "pane_id": pane }))
            .await
            .unwrap_err();
        assert!(crate::mux::mux_gone(&e, &["pane_not_found"]), "{e:#}");
        let e = t
            .call("workspace.close", json!({ "workspace_id": win }))
            .await
            .unwrap_err();
        assert!(crate::mux::mux_gone(&e, &["workspace_not_found"]), "{e:#}");
        assert_eq!(
            srv.tmux(&["list-panes", "-s", "-t", "=fleet", "-F", "#{pane_id}"])
                .trim(),
            own,
            "only the person's pane is left"
        );
    }

    #[tokio::test]
    async fn a_worktree_is_made_under_the_worktree_root_and_removed_with_its_window() {
        let Some(srv) = Server::start() else { return };
        let t = &srv.tmux;
        let d = tempfile::tempdir().unwrap();
        let repo = d.path().join("repo");
        std::fs::create_dir(&repo).unwrap();
        let git = |dir: &std::path::Path, args: &[&str]| {
            let out = std::process::Command::new("git")
                .args(args)
                .current_dir(dir)
                .output()
                .unwrap();
            assert!(out.status.success(), "{out:?}");
            String::from_utf8_lossy(&out.stdout).into_owned()
        };
        git(&repo, &["init", "-q", "-b", "main"]);
        git(&repo, &["config", "maintenance.auto", "false"]);
        git(
            &repo,
            &[
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@t",
                "commit",
                "-q",
                "--allow-empty",
                "-m",
                "i",
            ],
        );
        // The root is behind a link, as a person's may be and as every temp folder of a Mac is
        // (`/var`): the tree is answered by its real path, the one `git worktree list` says.
        std::fs::create_dir(d.path().join("there")).unwrap();
        std::os::unix::fs::symlink(d.path().join("there"), d.path().join("linked")).unwrap();
        let root = d.path().join("linked").join("trees");
        let made = t
            .worktree_create_in(
                &root,
                &json!({ "cwd": repo, "branch": "w/1", "base": "main", "label": "w-1" }),
            )
            .await
            .unwrap();
        let tree = made["worktree"]["path"].as_str().unwrap().to_string();
        let named = root.join("repo").join("w-1");
        assert_eq!(tree, crate::scan::real(&named.to_string_lossy()));
        assert_ne!(tree, named.to_string_lossy());
        assert_eq!(
            made["workspace"]["worktree"]["checkout_path"],
            tree.as_str()
        );
        assert!(git(&repo, &["worktree", "list"]).contains(&tree));
        let ws = made["workspace"]["workspace_id"].as_str().unwrap();
        let first = made["root_pane"]["pane_id"].clone();
        // The server this test started from the crate's dir sits in `/`, in no tree (M7).
        #[cfg(target_os = "linux")]
        assert_eq!(
            std::fs::read_link(format!("/proc/{}/cwd", t.server.load(Ordering::Relaxed))).unwrap(),
            Path::new("/")
        );
        t.call(
            "worktree.remove",
            json!({ "workspace_id": ws, "force": true }),
        )
        .await
        .unwrap();
        assert!(!std::path::Path::new(&tree).exists(), "the tree is gone");
        assert!(!git(&repo, &["worktree", "list"]).contains(&tree));
        // A branch already taken fails in git, before any window.
        assert!(
            t.worktree_create_in(
                &root,
                &json!({ "cwd": repo, "branch": "w/1", "base": "main", "label": "w-1" }),
            )
            .await
            .is_err()
        );
        assert!(t.rows().await.unwrap().is_empty(), "no window left");
        // The server outlived its last session (`exit-empty off`): the next pane is no `%0`
        // again, which the poll would take for the closed one.
        let again = t
            .worktree_create_in(
                &root,
                &json!({ "cwd": repo, "branch": "w/3", "base": "main", "label": "w-3" }),
            )
            .await
            .unwrap();
        assert_ne!(
            again["root_pane"]["pane_id"], first,
            "a pane id handed out twice"
        );
        // A `path` is taken as given (#779: a handoff's tree beside the gone one).
        let own = root.join("own-path");
        let at = t
            .worktree_create_in(
                &root,
                &json!({ "cwd": repo, "branch": "w/4", "base": "main", "label": "w-4", "path": own }),
            )
            .await
            .unwrap();
        assert_eq!(
            at["worktree"]["path"],
            crate::scan::real(&own.to_string_lossy())
        );
        // A window that cannot open takes back the tree and the branch git made: here no
        // server can start, its socket path too long for tmux.
        let broken = Tmux::new(&"x".repeat(120), "fleet").unwrap();
        assert!(
            broken
                .worktree_create_in(
                    &root,
                    &json!({ "cwd": repo, "branch": "w/2", "base": "main", "label": "w-2" }),
                )
                .await
                .is_err()
        );
        assert!(!root.join("repo").join("w-2").exists());
        assert!(!git(&repo, &["branch", "--list", "w/2"]).contains("w/2"));
    }
}
