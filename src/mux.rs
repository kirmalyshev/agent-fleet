//! The multiplexer port. The host and the CLI speak herdr's RPC vocabulary (`agent.list`,
//! `pane.send_input`, `events.subscribe` …) to a `Mux`: herdr answers it over its socket, as it
//! always has; Orca (orca.dev) answers it here, by translating each method into `orca … --json`
//! calls and its answer into herdr's reply shape; tmux answers it in `tmux.rs`. A method with
//! no equivalent fails with `unknown_method`, never a guess. Neither Orca nor tmux pushes events
//! on its CLI, so their subscriptions are one shared poller's diffs (`feed`), as the same event
//! lines herdr sends.

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use anyhow::{Context, Result, bail};
use serde_json::{Value, json};
use tokio::sync::watch;

use crate::host::NotTaken;

/// Which multiplexer a host runs its agents in: machine fleet.toml
/// `mux = "herdr" | "orca" | "tmux"`.
#[derive(Clone, Debug)]
pub enum Mux {
    /// herdr, at its socket.
    Herdr(PathBuf),
    /// Orca, through its CLI.
    Orca(Arc<Orca>),
    /// tmux, through its CLI, on the fleet's own server.
    Tmux(Arc<crate::tmux::Tmux>),
    /// Herdr App's herdr-core, over its JSON-RPC socket.
    HerdrApp(Arc<crate::herdr_app::HerdrApp>),
}

/// The same herdr socket, or the very same Orca or tmux.
impl PartialEq for Mux {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Mux::Herdr(a), Mux::Herdr(b)) => a == b,
            (Mux::Orca(a), Mux::Orca(b)) => Arc::ptr_eq(a, b),
            (Mux::Tmux(a), Mux::Tmux(b)) => Arc::ptr_eq(a, b),
            (Mux::HerdrApp(a), Mux::HerdrApp(b)) => Arc::ptr_eq(a, b),
            _ => false,
        }
    }
}

impl Mux {
    /// herdr at `sock`.
    pub fn herdr(sock: impl Into<PathBuf>) -> Self {
        Mux::Herdr(sock.into())
    }

    /// Orca through the CLI at `bin`, for the fleet `instance` its panes' CLI talks to.
    pub fn orca(bin: impl Into<PathBuf>, instance: &str) -> Self {
        let mut o = Orca::new(bin.into());
        o.instance = instance.to_string();
        Mux::Orca(Arc::new(o))
    }

    /// For the host's start line: `herdr=<socket>`, as it always read, `orca=<cli>`, or
    /// `tmux=<server>/<session>`.
    pub fn describe(&self) -> String {
        match self {
            Mux::Herdr(s) => format!("herdr={}", s.display()),
            Mux::Orca(o) => format!("orca={}", o.bin.display()),
            Mux::Tmux(t) => format!("tmux={}", t.describe()),
            Mux::HerdrApp(a) => format!("herdr-app={}", a.describe()),
        }
    }

    /// The fleet instance a pane's `agent-fleet` must be told (`spawn::pane_identity`): a
    /// herdr pane's CLI finds it from its `HERDR_*` env; an Orca or tmux pane has none.
    pub fn told_instance(&self) -> Option<&str> {
        match self {
            Mux::Herdr(_) => None,
            Mux::Orca(o) => Some(&o.instance),
            Mux::Tmux(t) => Some(&t.instance),
            Mux::HerdrApp(a) => Some(a.told_instance()),
        }
    }

    /// Whether process `pid` runs in one of this multiplexer's panes, besides herdr's (which
    /// every host counts), so it is no unmanaged agent: under Orca's terminal host, or under
    /// the fleet's own tmux server (never a person's own tmux).
    pub fn holds(&self, procs: &crate::scan::Procs, pid: u32) -> bool {
        match self {
            Mux::Herdr(_) => false,
            Mux::Orca(_) => ORCA_TERMINAL_HOST.iter().any(|n| procs.under(pid, n)),
            Mux::Tmux(t) => t.holds(procs, pid),
            Mux::HerdrApp(a) => a.holds(procs, pid),
        }
    }

    /// Whether a closed workspace took its panes with it: herdr's and tmux's (a window) do;
    /// Orca's `workspace.close` is a no-op (#700).
    pub fn workspace_close_closes_panes(&self) -> bool {
        !matches!(self, Mux::Orca(_))
    }

    /// Whether herdr's worktree dir is this host's orphan ground (#721): a herdr host's, and a
    /// tmux host's, which makes its trees there too (`Tmux::worktree_create_in`). Orca's agents
    /// never live there. Other instances' trees there are kept out by their instance log.
    pub fn reads_herdr_ground(&self) -> bool {
        match self {
            Mux::Herdr(_) | Mux::Tmux(_) => true,
            Mux::Orca(_) | Mux::HerdrApp(_) => false,
        }
    }
}

/// The Orca CLI: `orca` on macOS, `orca-ide` on Linux (Orca's install docs).
pub const ORCA_BIN: &str = if cfg!(target_os = "linux") {
    "orca-ide"
} else {
    "orca"
};

/// The host's multiplexer: herdr needs its socket; Orca and tmux need none. tmux runs the
/// fleet `session` as a tmux session on the instance's own server (`tmux::Tmux::new`).
pub fn for_host(
    kind: crate::setup::MuxKind,
    socket: Option<PathBuf>,
    instance: &str,
    session: &str,
    data_dir: &Path,
) -> Result<Mux> {
    match (kind, socket) {
        (crate::setup::MuxKind::Orca, _) => Ok(Mux::orca(ORCA_BIN, instance)),
        (crate::setup::MuxKind::Tmux, _) => Ok(Mux::Tmux(Arc::new(crate::tmux::Tmux::new(
            instance, session,
        )?))),
        (crate::setup::MuxKind::HerdrApp, Some(s)) => {
            Ok(Mux::HerdrApp(Arc::new(crate::herdr_app::HerdrApp::new(
                s,
                instance,
                session,
                data_dir.join("herdr-app-worktrees.json"),
            )?)))
        }
        (crate::setup::MuxKind::HerdrApp, None) => {
            bail!("mux = \"herdr-app\" needs core_socket in the machine's fleet.toml")
        }
        (crate::setup::MuxKind::Herdr, Some(s)) => Ok(Mux::herdr(s)),
        (crate::setup::MuxKind::Herdr, None) => {
            bail!(
                "no herdr socket: pass --herdr-socket (or HERDR_SOCKET_PATH), or set mux = \"orca\", \"tmux\" or \"herdr-app\" in the machine's fleet.toml"
            )
        }
    }
}

/// The title prefix that names an Orca terminal as a fleet agent: `fleet:<name>`. Orca's own
/// titles (a path, `~`) never carry it, so a terminal the fleet did not name stays unnamed.
pub const NAME_PREFIX: &str = "fleet:";

/// The `orca` error codes of a request refused before anything was done.
const REFUSED: [&str; 7] = [
    "selector_not_found",
    "terminal_not_found",
    "repo_not_found",
    "invalid_argument",
    "invalid_target",
    "method_not_found",
    "agent_prompt_blocked",
];

/// The names of Orca's terminal host process, argv[0]'s basename and Linux's 15-byte comm:
/// a process under it runs in an Orca terminal, as one under `herdr` runs in a herdr pane.
pub const ORCA_TERMINAL_HOST: [&str; 2] = ["orca-terminal-host", "orca-terminal-h"];

/// How often the shared poller reads the multiplexer's panes.
const POLL: Duration = Duration::from_millis(if cfg!(test) { 50 } else { 2_000 });
/// How often a wait re-reads a terminal or an agent's state.
pub(crate) const WAIT_POLL: Duration = Duration::from_millis(if cfg!(test) { 10 } else { 250 });
/// The most one `orca` or `tmux` call may take.
pub(crate) const CALL_TIMEOUT: Duration = Duration::from_secs(30);

/// One pane as the poller sees it: an Orca terminal, a tmux pane.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Pane {
    /// The fleet name: an Orca terminal's `fleet:` title, a tmux pane's `@fleet_name`.
    pub name: Option<String>,
    /// Orca's worktree of the terminal; tmux's current directory of the pane.
    pub cwd: String,
    /// The agent program in it: the one Orca detected, or the one under a tmux pane's process.
    pub kind: Option<String>,
    /// herdr's word for the agent's state.
    pub status: &'static str,
    /// The tmux server's pid; 0 on Orca. A restarted server hands out its pane ids again from
    /// `%0`, so the same id under another server is another pane.
    pub server: u32,
}

impl Pane {
    /// The same pane in two polls: the same id (the map's key) under the same server.
    fn same(&self, other: &Pane) -> bool {
        self.server == other.server
    }
}

/// Orca terminal handle, or tmux pane id (`%N`) → pane.
pub(crate) type Panes = BTreeMap<String, Pane>;

/// One poll: the panes, or why they could not be read.
pub(crate) type Shot = Result<Arc<Panes>, Arc<str>>;

/// Orca's agent state in herdr's words: `waiting` (needs a person) is herdr's `blocked`; Orca
/// has no `idle`, an agent at its prompt is `done`.
fn status_of(state: &str) -> &'static str {
    match state {
        "working" => "working",
        "blocked" | "waiting" => "blocked",
        "done" => "done",
        _ => "unknown",
    }
}

/// `terminal list` joined to `agent list` on the pane key (`tabId:leafId`).
pub(crate) fn join(terminals: &Value, agents: &Value) -> Panes {
    let mut by_key: HashMap<&str, &Value> = HashMap::new();
    for a in agents["agents"].as_array().into_iter().flatten() {
        if let Some(k) = a["paneKey"].as_str() {
            by_key.insert(k, a);
        }
    }
    let mut out = Panes::new();
    for t in terminals["terminals"].as_array().into_iter().flatten() {
        let Some(handle) = t["handle"].as_str() else {
            continue;
        };
        let key = format!(
            "{}:{}",
            t["tabId"].as_str().unwrap_or_default(),
            t["leafId"].as_str().unwrap_or_default()
        );
        let agent = by_key.get(key.as_str());
        out.insert(
            handle.to_string(),
            Pane {
                name: t["title"]
                    .as_str()
                    .and_then(|s| s.strip_prefix(NAME_PREFIX))
                    .filter(|n| !n.is_empty())
                    .map(str::to_string),
                cwd: t["worktreePath"].as_str().unwrap_or_default().to_string(),
                kind: agent.and_then(|a| a["agent"].as_str()).map(str::to_string),
                status: agent.map_or("unknown", |a| {
                    status_of(a["state"].as_str().unwrap_or_default())
                }),
                server: 0,
            },
        );
    }
    out
}

/// A pane in herdr's `agent.get` / `agent.list` shape.
fn info(handle: &str, p: &Pane) -> Value {
    json!({
        "pane_id": handle,
        "name": p.name,
        "agent": p.kind,
        "agent_status": p.status,
        "cwd": p.cwd,
        "workspace_id": p.cwd,
    })
}

/// The pane `target` names: its handle, else its fleet name.
fn find<'a>(panes: &'a Panes, target: &str) -> Option<(&'a String, &'a Pane)> {
    panes.get_key_value(target).or_else(|| {
        panes
            .iter()
            .find(|(_, p)| p.name.as_deref() == Some(target))
    })
}

/// herdr key names as the bytes a terminal takes.
fn key_bytes(keys: &Value) -> Result<String> {
    let mut out = String::new();
    for k in keys.as_array().into_iter().flatten() {
        out.push_str(match k.as_str().unwrap_or_default() {
            "enter" => "\r",
            "ctrl+c" => "\u{3}",
            "escape" | "esc" => "\u{1b}",
            "tab" => "\t",
            "ctrl+u" => "\u{15}",
            "backspace" => "\u{7f}",
            other => return Err(NotTaken(format!("invalid_key: {other:?}")).into()),
        });
    }
    Ok(out)
}

/// An error after Orca may have acted: no longer `NotTaken`, so no caller takes the request
/// for one that never happened and repeats it.
pub(crate) fn acted(e: anyhow::Error) -> anyhow::Error {
    anyhow::anyhow!("{e:#}")
}

/// One subscription's wish, from herdr's `events.subscribe` list.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Want {
    Detected,
    Closed,
    Status(String),
}

pub(crate) fn wants_of(subs: &Value) -> Vec<Want> {
    subs.as_array()
        .into_iter()
        .flatten()
        .filter_map(|s| match s["type"].as_str()? {
            "pane.agent_detected" => Some(Want::Detected),
            "pane.closed" | "pane.exited" => Some(Want::Closed),
            "pane.agent_status_changed" => Some(Want::Status(s["pane_id"].as_str()?.to_string())),
            // workspace.closed: an Orca workspace is its tree's terminals, a tmux one its window's
            // panes, each told closed on its own.
            _ => None,
        })
        // `pane.closed` and `pane.exited` are one polled event: a closed pane is told once.
        .fold(Vec::new(), |mut out, w| {
            if !out.contains(&w) {
                out.push(w);
            }
            out
        })
}

/// The event lines herdr would have sent for the move from `old` to `new`, in its spelling:
/// the global events underscored, the per-pane one dotted.
fn diff(old: &Panes, new: &Panes, wants: &[Want]) -> Vec<String> {
    let mut out = Vec::new();
    // The pane `h` of `old`, still there in `new`.
    let kept = |h: &String| old.get(h).filter(|o| new.get(h).is_some_and(|n| n.same(o)));
    // Closes first: an id a restarted server gave again must be down before it is detected.
    let closes_first = wants
        .iter()
        .filter(|w| matches!(w, Want::Closed))
        .chain(wants.iter().filter(|w| !matches!(w, Want::Closed)));
    for w in closes_first {
        match w {
            Want::Detected => {
                for (h, p) in new {
                    let before = kept(h).and_then(|o| o.kind.as_ref());
                    if p.kind.is_some() && before.is_none() {
                        out.push(
                            json!({ "event": "pane_agent_detected", "data": { "pane_id": h } })
                                .to_string(),
                        );
                    }
                }
            }
            Want::Closed => {
                for h in old.keys().filter(|h| kept(h).is_none()) {
                    out.push(
                        json!({ "event": "pane_closed", "data": { "pane_id": h } }).to_string(),
                    );
                }
            }
            Want::Status(h) => {
                // A pane gone is `pane_closed`'s news, not its agent leaving it: its feed ends
                // (`Feed::next`), as herdr's does (#730).
                let Some(p) = new.get(h).filter(|p| old.get(h).is_none_or(|o| o.same(p))) else {
                    continue;
                };
                let was = old.get(h).map(|p| (&p.kind, p.status));
                if was != Some((&p.kind, p.status)) {
                    let (agent, status) = match &p.kind {
                        Some(k) => (json!(k), p.status),
                        None => (Value::Null, "unknown"),
                    };
                    out.push(
                        json!({ "event": "pane.agent_status_changed", "data": {
                            "pane_id": h, "agent": agent, "agent_status": status } })
                        .to_string(),
                    );
                }
            }
        }
    }
    out
}

/// A polled subscription: the lines its diffs owe, oldest first. It ends when a poll fails, as
/// a herdr subscription ends when herdr hangs up (the host re-subscribes), and a per-pane one
/// when its pane is gone (#730).
pub struct Feed {
    rx: watch::Receiver<Shot>,
    prev: Arc<Panes>,
    wants: Vec<Want>,
    queue: VecDeque<String>,
    /// The pane a per-pane subscription watches is gone: it ends once its queue is told.
    ended: bool,
}

impl Feed {
    pub async fn next(&mut self) -> Option<String> {
        loop {
            if let Some(l) = self.queue.pop_front() {
                return Some(l);
            }
            if self.ended {
                return None;
            }
            self.rx.changed().await.ok()?;
            let shot = self.rx.borrow_and_update().clone();
            let new = match shot {
                Ok(new) => new,
                Err(why) => {
                    eprintln!("agent-fleet host: mux poll: {why}; the subscription ends");
                    return None;
                }
            };
            self.queue.extend(diff(&self.prev, &new, &self.wants));
            let gone = |h: &String| {
                new.get(h)
                    .is_none_or(|n| self.prev.get(h).is_some_and(|o| !n.same(o)))
            };
            self.ended = self
                .wants
                .iter()
                .any(|w| matches!(w, Want::Status(h) if gone(h)));
            self.prev = new;
        }
    }
}

/// A subscription to `subs` on the shared poller in `cell`, from the read `first`. The first
/// subscription starts the poller: `read` every `POLL`, for the life of the process.
pub(crate) fn feed<F, Fut>(
    cell: &OnceLock<watch::Sender<Shot>>,
    first: Panes,
    subs: &Value,
    read: F,
) -> Feed
where
    F: Fn() -> Fut + Send + 'static,
    Fut: std::future::Future<Output = Result<Panes>> + Send,
{
    let prev = Arc::new(first);
    let tx = cell.get_or_init(|| {
        let (tx, _) = watch::channel(Ok(prev.clone()));
        let txc = tx.clone();
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(POLL).await;
                let shot = read()
                    .await
                    .map(Arc::new)
                    .map_err(|e| Arc::<str>::from(format!("{e:#}")));
                let _ = txc.send_replace(shot);
            }
        });
        tx
    });
    Feed {
        rx: tx.subscribe(),
        prev,
        wants: wants_of(subs),
        queue: VecDeque::new(),
        ended: false,
    }
}

/// Orca, through its CLI.
pub struct Orca {
    bin: PathBuf,
    /// The fleet instance its panes' `agent-fleet` talks to. A herdr pane's CLI finds it from
    /// `HERDR_SESSION`; an Orca pane is told (`spawn::pane_identity`).
    pub(crate) instance: String,
    /// Terminal handle → its shell's pid, as `terminal create` answered: Orca's list has no pid.
    shells: Mutex<HashMap<String, u32>>,
    /// Terminal handle → the fleet name this host gave it (`agent.start`, `agent.rename`).
    names: Mutex<HashMap<String, String>>,
    /// The shared poller's latest read, once a subscription started it.
    feed: OnceLock<watch::Sender<Shot>>,
}

impl std::fmt::Debug for Orca {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Orca").field("bin", &self.bin).finish()
    }
}

impl Orca {
    fn new(bin: PathBuf) -> Self {
        Self {
            bin,
            instance: String::new(),
            shells: Mutex::new(HashMap::new()),
            names: Mutex::new(HashMap::new()),
            feed: OnceLock::new(),
        }
    }

    /// `orca <args> --json`'s `result`. A refusal (`ok: false`) or a CLI that never ran is
    /// `NotTaken`: Orca did not act on it.
    async fn run(&self, args: &[&str]) -> Result<Value> {
        let what = args.iter().take(2).copied().collect::<Vec<_>>().join(" ");
        let out = tokio::time::timeout(
            CALL_TIMEOUT,
            tokio::process::Command::new(&self.bin)
                .args(args)
                .arg("--json")
                .stdin(std::process::Stdio::null())
                .kill_on_drop(true)
                .output(),
        )
        .await
        .with_context(|| format!("orca {what}: no answer in {CALL_TIMEOUT:?}"))?
        .map_err(|e| {
            let why = format!("run {}: {e}", self.bin.display());
            // Not started at all is certain; a failure once it ran is not.
            match e.kind() {
                std::io::ErrorKind::NotFound | std::io::ErrorKind::PermissionDenied => {
                    anyhow::Error::from(NotTaken(why))
                }
                _ => anyhow::anyhow!(why),
            }
        })?;
        let v: Value = serde_json::from_slice(&out.stdout).with_context(|| {
            format!(
                "orca {what}: unreadable answer (exit {}): {}",
                out.status,
                String::from_utf8_lossy(&out.stderr).trim()
            )
        })?;
        if v["ok"] != json!(true) {
            let e = &v["error"];
            let code = e["code"].as_str().unwrap_or("error");
            let why = format!(
                "orca {what}: {code}: {}",
                e["message"].as_str().unwrap_or_default()
            );
            // Only a request Orca refused before acting is `NotTaken`: after a transport or
            // runtime failure it may have acted (Orca says to check before retrying).
            return Err(if REFUSED.contains(&code) {
                NotTaken(why).into()
            } else {
                anyhow::anyhow!(why)
            });
        }
        Ok(v["result"].clone())
    }

    /// Orca's terminals and their agents. A name this host gave wins over the title, which a
    /// program in the terminal may repaint; the title names a pane after a host restart.
    pub(crate) async fn panes(&self) -> Result<Panes> {
        let t = self.run(&["terminal", "list", "--limit", "1000"]).await?;
        let a = self.run(&["agent", "list"]).await?;
        if !t["terminals"].is_array() || !a["agents"].is_array() {
            bail!("orca answered terminal list or agent list without its array");
        }
        let mut panes = join(&t, &a);
        for (h, n) in self.names.lock().unwrap().iter() {
            if let Some(p) = panes.get_mut(h) {
                p.name = Some(n.clone());
            }
        }
        Ok(panes)
    }

    async fn pane(&self, target: &str) -> Result<(String, Pane)> {
        let panes = self.panes().await?;
        find(&panes, target)
            .map(|(h, p)| (h.clone(), p.clone()))
            .ok_or_else(|| NotTaken(format!("pane_not_found: no Orca terminal {target:?}")).into())
    }

    async fn send(&self, handle: &str, text: &str, enter: bool) -> Result<()> {
        let mut args = vec!["terminal", "send", "--terminal", handle, "--text", text];
        if enter {
            args.push("--enter");
        }
        self.run(&args).await.map(|_| ())
    }

    async fn rename(&self, handle: &str, name: &str) -> Result<()> {
        let title = format!("{NAME_PREFIX}{name}");
        self.run(&[
            "terminal",
            "rename",
            "--terminal",
            handle,
            "--title",
            &title,
        ])
        .await?;
        self.names
            .lock()
            .unwrap()
            .insert(handle.to_string(), name.to_string());
        Ok(())
    }

    /// A new terminal in `tree`; for a tree Orca did not make, its repo is added and set to
    /// show such trees first (Orca hides them by default, and cannot open a terminal there).
    async fn terminal_in(&self, tree: &str) -> Result<String> {
        let sel = format!("path:{tree}");
        let made = match self.run(&["terminal", "create", "--worktree", &sel]).await {
            Err(e) if format!("{e:#}").contains("selector_not_found") => {
                let repo = main_checkout(tree).await?;
                self.run(&["repo", "add", "--path", &repo]).await?;
                let rsel = format!("path:{repo}");
                self.run(&[
                    "repo",
                    "set",
                    "--repo",
                    &rsel,
                    "--external-worktree-visibility",
                    "show",
                ])
                .await?;
                self.run(&["terminal", "create", "--worktree", &sel])
                    .await?
            }
            r => r?,
        };
        let t = &made["terminal"];
        let handle = t["handle"]
            .as_str()
            .context("orca terminal create: no handle")?
            .to_string();
        if let Some(pid) = t["processId"].as_u64() {
            self.shells
                .lock()
                .unwrap()
                .insert(handle.clone(), pid as u32);
        }
        Ok(handle)
    }

    /// The visible screen of terminal `handle`, as herdr's `pane.read` / `agent.read` answer it.
    async fn screen(&self, handle: &str) -> Result<Value> {
        let r = self
            .run(&["terminal", "read", "--terminal", handle, "--screen"])
            .await?;
        let text = r["terminal"]["tail"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .collect::<Vec<_>>()
            .join("\n");
        Ok(json!({ "read": { "text": text } }))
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
            // A failed read is waited through: only the deadline ends the wait.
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

    /// One herdr method, answered by Orca.
    pub async fn call(self: &Arc<Self>, method: &str, p: Value) -> Result<Value> {
        let s = |k: &str| p[k].as_str().unwrap_or_default().to_string();
        match method {
            "ping" => {
                let st = self.run(&["status"]).await?;
                let state = st["runtime"]["state"].as_str().unwrap_or("unknown");
                if state != "ready" {
                    return Err(NotTaken(format!("orca runtime is {state}, not ready")).into());
                }
                Ok(json!({ "protocol": crate::host::HERDR_PROTOCOL }))
            }
            "agent.list" => {
                let panes = self.panes().await?;
                let agents: Vec<Value> = panes
                    .iter()
                    .filter(|(_, p)| p.kind.is_some() || p.name.is_some())
                    .map(|(h, p)| info(h, p))
                    .collect();
                Ok(json!({ "agents": agents }))
            }
            "agent.get" => {
                let (h, pane) = self.pane(&s("target")).await?;
                Ok(json!({ "agent": info(&h, &pane) }))
            }
            "agent.rename" => {
                let (h, _) = self.pane(&s("target")).await?;
                self.rename(&h, &s("name")).await?;
                Ok(json!({}))
            }
            "pane.process_info" => {
                let pane = s("pane_id");
                let pid = self.shells.lock().unwrap().get(&pane).copied();
                match pid {
                    Some(pid) => Ok(json!({ "process_info": { "shell_pid": pid } })),
                    // Orca lists no pid, and macOS hides a platform shell's environment, so a
                    // terminal made before this host started has none known (#626 follow-up).
                    None => {
                        bail!("orca: no shell pid known for {pane} (made before this host started)")
                    }
                }
            }
            "workspace.create" => {
                let tree = s("cwd");
                let h = self.terminal_in(&tree).await?;
                Ok(json!({
                    "root_pane": { "pane_id": h },
                    "workspace": { "workspace_id": tree, "worktree": { "checkout_path": tree } },
                }))
            }
            "worktree.create" => {
                let (checkout, branch) = (s("cwd"), s("branch"));
                self.run(&["repo", "add", "--path", &checkout]).await?;
                let repo = format!("path:{checkout}");
                let made = self
                    .run(&[
                        "worktree",
                        "create",
                        "--name",
                        &branch,
                        "--repo",
                        &repo,
                        "--branch",
                        &branch,
                        "--base-branch",
                        &s("base"),
                        "--no-parent",
                        "--setup",
                        "skip",
                    ])
                    .await?;
                let wt = &made["worktree"];
                let tree = wt["path"]
                    .as_str()
                    .context("orca worktree create: no path")?
                    .to_string();
                // Orca suffixes a taken branch name; the fleet's branch is the one asked for.
                let got = wt["branch"].as_str().unwrap_or_default();
                if got != format!("refs/heads/{branch}") {
                    // Orca's own tree on its own branch: removed, or each retry leaves one.
                    let sel = format!("path:{tree}");
                    let gone = self
                        .run(&[
                            "worktree",
                            "rm",
                            "--worktree",
                            &sel,
                            "--force",
                            "--delete-branch",
                        ])
                        .await;
                    bail!(
                        "orca made branch {got:?} at {tree}, not {branch:?}{}",
                        match gone {
                            Ok(_) => "; removed it".to_string(),
                            Err(e) => format!("; left it ({e:#})"),
                        }
                    );
                }
                // Orca opens a first terminal in a new tree; its shell would hold the tree
                // against the retire. The fleet's own terminal is made next, with its pid.
                let sel = format!("path:{tree}");
                let own = self
                    .run(&["terminal", "list", "--worktree", &sel])
                    .await
                    .map_err(acted)?;
                for t in own["terminals"].as_array().into_iter().flatten() {
                    if let Some(h) = t["handle"].as_str() {
                        // Gone already is as good: the spawn's own terminal is what matters.
                        if let Err(e) = self.run(&["terminal", "close", "--terminal", h]).await {
                            eprintln!("agent-fleet host: orca: close {h} in {tree}: {e:#}");
                        }
                    }
                }
                let h = self.terminal_in(&tree).await.map_err(acted)?;
                Ok(json!({
                    "root_pane": { "pane_id": h },
                    "workspace": { "workspace_id": tree },
                    "worktree": { "path": tree },
                }))
            }
            "pane.send_input" => {
                let enter = p["keys"]
                    .as_array()
                    .is_some_and(|k| k.iter().any(|k| k == "enter"));
                self.send(&s("pane_id"), &s("text"), enter).await?;
                Ok(json!({}))
            }
            "pane.send_keys" => {
                self.send(&s("pane_id"), &key_bytes(&p["keys"])?, false)
                    .await?;
                Ok(json!({}))
            }
            "agent.send_keys" => {
                let (h, _) = self.pane(&s("target")).await?;
                self.send(&h, &key_bytes(&p["keys"])?, false).await?;
                Ok(json!({}))
            }
            "pane.wait_for_output" => {
                let (pane, marker) = (
                    s("pane_id"),
                    p["match"]["value"].as_str().unwrap_or_default(),
                );
                let lines = p["lines"].as_u64().unwrap_or(80).to_string();
                let ms = p["timeout_ms"].as_u64().unwrap_or(2_000);
                let deadline = tokio::time::Instant::now() + Duration::from_millis(ms);
                loop {
                    let r = self
                        .run(&["terminal", "read", "--terminal", &pane, "--limit", &lines])
                        .await?;
                    let tail = r["terminal"]["tail"]
                        .as_array()
                        .cloned()
                        .unwrap_or_default();
                    if tail
                        .iter()
                        .filter_map(Value::as_str)
                        .any(|l| l.contains(marker))
                    {
                        return Ok(json!({}));
                    }
                    if tokio::time::Instant::now() >= deadline {
                        bail!("timeout: {marker:?} not in {pane} after {ms} ms");
                    }
                    tokio::time::sleep(WAIT_POLL).await;
                }
            }
            "pane.read" => self.screen(&s("pane_id")).await,
            "agent.read" => {
                let (h, _) = self.pane(&s("target")).await?;
                self.screen(&h).await
            }
            "worktree.remove" => {
                let sel = format!("path:{}", s("workspace_id"));
                let mut args = vec!["worktree", "rm", "--worktree", &sel];
                if p["force"] == json!(true) {
                    args.push("--force");
                }
                self.run(&args).await?;
                Ok(json!({}))
            }
            "agent.start" => {
                let (pane, name) = (s("pane_id"), s("name"));
                self.rename(&pane, &name).await?;
                let argv: Vec<String> = std::iter::once(s("kind"))
                    .chain(
                        p["args"]
                            .as_array()
                            .into_iter()
                            .flatten()
                            .filter_map(Value::as_str)
                            .map(str::to_string),
                    )
                    .collect();
                let line = argv
                    .iter()
                    .map(|a| crate::rotate::sh_quote(a))
                    .collect::<Vec<_>>()
                    .join(" ");
                self.send(&pane, &line, true).await?;
                let ms = p["timeout_ms"].as_u64().unwrap_or(120_000);
                let deadline = tokio::time::Instant::now() + Duration::from_millis(ms);
                loop {
                    // Typed: from here a failure is not `NotTaken`.
                    if self.pane(&pane).await.map_err(acted)?.1.kind.is_some() {
                        return Ok(json!({}));
                    }
                    if tokio::time::Instant::now() >= deadline {
                        bail!("timeout: Orca detected no agent in {pane} after {ms} ms");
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
                let (h, _) = self.pane(&s("target")).await?;
                self.send(&h, &s("text"), true).await?;
                // Typed: a failed wait from here on is not `NotTaken`, or a ring is typed twice.
                if p["wait"].is_object() {
                    let ms = p["wait"]["timeout_ms"].as_u64().unwrap_or(30_000);
                    self.wait_state(&h, &p["wait"]["until"], ms)
                        .await
                        .map_err(acted)?;
                }
                Ok(json!({}))
            }
            "pane.close" => {
                let pane = s("pane_id");
                self.run(&["terminal", "close", "--terminal", &pane])
                    .await?;
                self.shells.lock().unwrap().remove(&pane);
                self.names.lock().unwrap().remove(&pane);
                Ok(json!({}))
            }
            // An Orca workspace is its tree's terminals: the pane close already closed the fleet's.
            "workspace.close" => Ok(json!({})),
            other => {
                Err(NotTaken(format!("unknown_method: {other} has no Orca equivalent")).into())
            }
        }
    }

    /// herdr's `events.subscribe`, from the shared poller.
    pub async fn subscribe(self: &Arc<Self>, subs: &Value) -> Result<Feed> {
        let me = self.clone();
        Ok(feed(&self.feed, self.panes().await?, subs, move || {
            let me = me.clone();
            async move { me.panes().await }
        }))
    }
}

/// The main checkout of the linked worktree `tree`: its common git dir's parent.
pub(crate) async fn main_checkout(tree: &str) -> Result<String> {
    let out = tokio::process::Command::new("git")
        .args([
            "-C",
            tree,
            "rev-parse",
            "--path-format=absolute",
            "--git-common-dir",
        ])
        .output()
        .await
        .context("git rev-parse")?;
    if !out.status.success() {
        bail!("{tree} is not a git worktree");
    }
    let common = String::from_utf8_lossy(&out.stdout).trim().to_string();
    Path::new(&common)
        .parent()
        .map(|p| p.to_string_lossy().into_owned())
        .context("no main checkout")
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// A stub `orca` in `dir`: it logs its argv (one call a line, args split by \x1f) to
    /// `calls` and answers `<cmd>-<sub>.json` (else `<cmd>.json`), or a refusal when there is
    /// none. A `<file>.then.json` next to it replaces the answer once it was given.
    pub(crate) fn stub(dir: &Path) -> Arc<Orca> {
        use std::os::unix::fs::PermissionsExt;
        let bin = dir.join("orca");
        std::fs::write(
            &bin,
            "#!/bin/sh\nd=\"$(dirname \"$0\")\"\nprintf '%s\\037' \"$@\" >> \"$d/calls\"\nprintf '\\n' >> \"$d/calls\"\nf=\"$d/$1-$2.json\"\n[ -f \"$f\" ] || f=\"$d/$1.json\"\nif [ -f \"$f\" ]; then cat \"$f\"; n=\"${f%.json}.then.json\"; [ -f \"$n\" ] && mv \"$n\" \"$f\"; else echo '{\"ok\":false,\"error\":{\"code\":\"invalid_argument\",\"message\":\"no_stub\"}}'; fi\n",
        )
        .unwrap();
        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
        Arc::new(Orca::new(bin))
    }

    fn answer(dir: &Path, cmd: &str, result: Value) {
        let v = json!({ "ok": true, "result": result });
        // Written whole and renamed: a poll mid-write never reads half a file.
        let tmp = dir.join(format!(".{cmd}.tmp"));
        std::fs::write(&tmp, v.to_string()).unwrap();
        std::fs::rename(tmp, dir.join(format!("{cmd}.json"))).unwrap();
    }

    /// `answer`'s next answer to `cmd`, after the current one was given once.
    fn then(dir: &Path, cmd: &str, v: Value) {
        std::fs::write(dir.join(format!("{cmd}.then.json")), v.to_string()).unwrap();
    }

    fn calls(dir: &Path) -> Vec<Vec<String>> {
        std::fs::read_to_string(dir.join("calls"))
            .unwrap_or_default()
            .lines()
            .map(|l| {
                l.split('\u{1f}')
                    .filter(|a| !a.is_empty())
                    .map(str::to_string)
                    .collect()
            })
            .collect()
    }

    fn terminal(handle: &str, title: &str, tree: &str, tab: &str) -> Value {
        json!({ "handle": handle, "title": title, "worktreePath": tree, "tabId": tab, "leafId": "l" })
    }

    /// The user's own shell, a fleet-named terminal back at its shell, and a fleet agent working.
    fn three(dir: &Path) {
        answer(
            dir,
            "terminal-list",
            json!({ "terminals": [
                terminal("term_own", "~", "/home", "t0"),
                terminal("term_idle", "fleet:w-1", "/trees/w-1", "t1"),
                terminal("term_busy", "fleet:w-2", "/trees/w-2", "t2"),
            ]}),
        );
        answer(
            dir,
            "agent-list",
            json!({ "agents": [{ "paneKey": "t2:l", "agent": "claude", "state": "working" }] }),
        );
    }

    #[test]
    fn orca_states_read_as_herdrs() {
        assert_eq!(status_of("working"), "working");
        assert_eq!(status_of("blocked"), "blocked");
        assert_eq!(status_of("waiting"), "blocked", "needs a person");
        assert_eq!(status_of("done"), "done");
        assert_eq!(status_of("asleep"), "unknown");
    }

    #[tokio::test]
    async fn agent_list_has_the_fleets_terminals_in_herdrs_shape_and_not_the_users_own() {
        let d = tempfile::tempdir().unwrap();
        three(d.path());
        let o = stub(d.path());
        let got = o.call("agent.list", json!({})).await.unwrap();
        assert_eq!(
            got,
            json!({ "agents": [
                { "pane_id": "term_busy", "name": "w-2", "agent": "claude", "agent_status": "working",
                  "cwd": "/trees/w-2", "workspace_id": "/trees/w-2" },
                { "pane_id": "term_idle", "name": "w-1", "agent": null, "agent_status": "unknown",
                  "cwd": "/trees/w-1", "workspace_id": "/trees/w-1" },
            ]})
        );
        // By name or handle; a pane at its shell has no running agent, as herdr's (#402).
        let busy = o
            .call("agent.get", json!({ "target": "w-2" }))
            .await
            .unwrap();
        assert!(crate::host::running_agent(&busy).is_some());
        let idle = o
            .call("agent.get", json!({ "target": "term_idle" }))
            .await
            .unwrap();
        assert!(crate::host::running_agent(&idle).is_none());
        let e = o
            .call("agent.get", json!({ "target": "nobody" }))
            .await
            .unwrap_err();
        assert!(format!("{e:#}").contains("pane_not_found"), "{e:#}");
    }

    #[tokio::test]
    async fn a_new_worktree_is_orcas_with_the_fleets_branch_and_a_terminal_in_it() {
        let d = tempfile::tempdir().unwrap();
        let o = stub(d.path());
        answer(d.path(), "repo-add", json!({}));
        answer(
            d.path(),
            "worktree-create",
            json!({ "worktree": { "path": "/ws/r/w-1", "branch": "refs/heads/w-1" } }),
        );
        answer(
            d.path(),
            "terminal-create",
            json!({ "terminal": { "handle": "term_1", "processId": 4242 } }),
        );
        // Orca opens a first terminal in a new tree itself: its shell would hold the tree.
        answer(
            d.path(),
            "terminal-list",
            json!({ "terminals": [terminal("term_orcas", "../w-1", "/ws/r/w-1", "t9")] }),
        );
        answer(d.path(), "terminal-close", json!({}));
        let got = o
            .call(
                "worktree.create",
                json!({ "cwd": "/co/r", "branch": "w-1", "base": "origin/main", "label": "x" }),
            )
            .await
            .unwrap();
        assert_eq!(got["root_pane"]["pane_id"], "term_1");
        assert_eq!(got["workspace"]["workspace_id"], "/ws/r/w-1");
        assert_eq!(got["worktree"]["path"], "/ws/r/w-1");
        let c = calls(d.path());
        assert_eq!(c[0], ["repo", "add", "--path", "/co/r", "--json"]);
        assert_eq!(
            c[1],
            [
                "worktree",
                "create",
                "--name",
                "w-1",
                "--repo",
                "path:/co/r",
                "--branch",
                "w-1",
                "--base-branch",
                "origin/main",
                "--no-parent",
                "--setup",
                "skip",
                "--json"
            ]
        );
        assert_eq!(
            c[2],
            ["terminal", "list", "--worktree", "path:/ws/r/w-1", "--json"]
        );
        assert_eq!(
            c[3],
            ["terminal", "close", "--terminal", "term_orcas", "--json"]
        );
        assert_eq!(
            c[4],
            [
                "terminal",
                "create",
                "--worktree",
                "path:/ws/r/w-1",
                "--json"
            ]
        );
        // The shell's pid is what `terminal create` said: Orca's list has none.
        let info = o
            .call("pane.process_info", json!({ "pane_id": "term_1" }))
            .await
            .unwrap();
        assert_eq!(info["process_info"]["shell_pid"], 4242);
        // Closed, it is forgotten.
        answer(d.path(), "terminal-close", json!({}));
        o.call("pane.close", json!({ "pane_id": "term_1" }))
            .await
            .unwrap();
        assert_eq!(
            calls(d.path()).last().unwrap(),
            &["terminal", "close", "--terminal", "term_1", "--json"]
        );
        assert!(
            o.call("pane.process_info", json!({ "pane_id": "term_1" }))
                .await
                .is_err()
        );
    }

    #[tokio::test]
    async fn a_suffixed_branch_is_refused() {
        let d = tempfile::tempdir().unwrap();
        let o = stub(d.path());
        answer(d.path(), "repo-add", json!({}));
        answer(
            d.path(),
            "worktree-create",
            json!({ "worktree": { "path": "/ws/r/w-1-2", "branch": "refs/heads/w-1-2" } }),
        );
        let e = o
            .call(
                "worktree.create",
                json!({ "cwd": "/co/r", "branch": "w-1", "base": "origin/main" }),
            )
            .await
            .unwrap_err();
        assert!(format!("{e:#}").contains("not \"w-1\""), "{e:#}");
        assert_eq!(
            calls(d.path()).last().unwrap(),
            &[
                "worktree",
                "rm",
                "--worktree",
                "path:/ws/r/w-1-2",
                "--force",
                "--delete-branch",
                "--json"
            ],
            "Orca's suffixed tree is removed, or each retry leaves one"
        );
    }

    #[tokio::test]
    async fn agent_start_names_the_terminal_types_the_quoted_argv_and_waits_for_the_agent() {
        let d = tempfile::tempdir().unwrap();
        let o = stub(d.path());
        three(d.path());
        answer(d.path(), "terminal-rename", json!({}));
        answer(d.path(), "terminal-send", json!({}));
        let dir = d.path().to_path_buf();
        // Orca's hooks report the agent a moment after it is typed.
        let later = tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(100)).await;
            answer(
                &dir,
                "agent-list",
                json!({ "agents": [
                    { "paneKey": "t1:l", "agent": "claude", "state": "done" },
                    { "paneKey": "t2:l", "agent": "claude", "state": "working" },
                ]}),
            );
        });
        o.call(
            "agent.start",
            json!({ "name": "w-1", "kind": "claude", "pane_id": "term_idle",
                    "args": ["--model", "a b"], "timeout_ms": 5_000 }),
        )
        .await
        .unwrap();
        later.await.unwrap();
        // The program repaints its terminal's title: the name this host gave still holds.
        answer(
            d.path(),
            "terminal-list",
            json!({ "terminals": [terminal("term_idle", "✳ Claude Code", "/trees/w-1", "t1")] }),
        );
        let got = o
            .call("agent.get", json!({ "target": "w-1" }))
            .await
            .unwrap();
        assert_eq!(got["agent"]["pane_id"], "term_idle");
        assert_eq!(got["agent"]["name"], "w-1");
        let c = calls(d.path());
        assert_eq!(
            c[0],
            [
                "terminal",
                "rename",
                "--terminal",
                "term_idle",
                "--title",
                "fleet:w-1",
                "--json"
            ]
        );
        assert_eq!(
            c[1],
            [
                "terminal",
                "send",
                "--terminal",
                "term_idle",
                "--text",
                "claude --model 'a b'",
                "--enter",
                "--json"
            ]
        );
    }

    #[tokio::test]
    async fn keys_go_as_bytes_and_an_unknown_one_is_a_permanent_refusal() {
        let d = tempfile::tempdir().unwrap();
        let o = stub(d.path());
        answer(d.path(), "terminal-send", json!({}));
        o.call(
            "pane.send_keys",
            json!({ "pane_id": "term_1", "keys": ["ctrl+c"] }),
        )
        .await
        .unwrap();
        assert_eq!(
            calls(d.path())[0],
            [
                "terminal",
                "send",
                "--terminal",
                "term_1",
                "--text",
                "\u{3}",
                "--json"
            ]
        );
        let e = o
            .call(
                "pane.send_keys",
                json!({ "pane_id": "term_1", "keys": ["f13"] }),
            )
            .await
            .unwrap_err();
        assert!(format!("{e:#}").contains("invalid_key"), "{e:#}");
        assert!(e.downcast_ref::<NotTaken>().is_some(), "nothing was typed");
    }

    #[tokio::test]
    async fn a_prompt_is_typed_with_enter_and_waits_for_the_state_it_asks() {
        let d = tempfile::tempdir().unwrap();
        let o = stub(d.path());
        three(d.path());
        answer(d.path(), "terminal-send", json!({}));
        o.call(
            "agent.prompt",
            json!({ "target": "w-2", "text": "[agent-fleet a→w-2] INFO x",
                    "wait": { "until": ["working", "blocked"], "timeout_ms": 1_000 } }),
        )
        .await
        .unwrap();
        assert!(calls(d.path()).contains(&vec![
            "terminal".to_string(),
            "send".into(),
            "--terminal".into(),
            "term_busy".into(),
            "--text".into(),
            "[agent-fleet a→w-2] INFO x".into(),
            "--enter".into(),
            "--json".into(),
        ]));
        let e = o
            .call(
                "agent.wait",
                json!({ "target": "w-2", "until": ["done"], "timeout_ms": 50 }),
            )
            .await
            .unwrap_err();
        assert!(format!("{e:#}").contains("timeout"), "{e:#}");
    }

    #[tokio::test]
    async fn a_refusal_and_an_unmapped_method_are_not_taken() {
        let d = tempfile::tempdir().unwrap();
        let o = stub(d.path());
        let e = o.call("agent.list", json!({})).await.unwrap_err();
        assert!(e.downcast_ref::<NotTaken>().is_some());
        assert!(format!("{e:#}").contains("no_stub"), "{e:#}");
        // A runtime failure may come after Orca acted: not `NotTaken`.
        answer(d.path(), "terminal-list", json!({ "terminals": [] }));
        std::fs::write(
            d.path().join("agent-list.json"),
            json!({ "ok": false, "error": { "code": "runtime_unavailable", "message": "x" } })
                .to_string(),
        )
        .unwrap();
        let e = o.call("agent.list", json!({})).await.unwrap_err();
        assert!(e.downcast_ref::<NotTaken>().is_none(), "{e:#}");
        let e = o.call("agent.focus", json!({})).await.unwrap_err();
        assert!(format!("{e:#}").contains("unknown_method"), "{e:#}");
        answer(
            d.path(),
            "status",
            json!({ "runtime": { "state": "not_running" } }),
        );
        let e = o.call("ping", json!({})).await.unwrap_err();
        assert!(format!("{e:#}").contains("not_running"), "{e:#}");
        answer(
            d.path(),
            "status",
            json!({ "runtime": { "state": "ready" } }),
        );
        let pong = o.call("ping", json!({})).await.unwrap();
        assert_eq!(pong["protocol"], crate::host::HERDR_PROTOCOL);
    }

    #[tokio::test]
    async fn a_subscription_yields_herdrs_events_from_the_polls_diffs() {
        let d = tempfile::tempdir().unwrap();
        let o = stub(d.path());
        three(d.path());
        let mut all = o
            .subscribe(&json!([{ "type": "pane.agent_detected" }, { "type": "pane.closed" }]))
            .await
            .unwrap();
        let mut one = o
            .subscribe(&json!([{ "type": "pane.agent_status_changed", "pane_id": "term_busy" }]))
            .await
            .unwrap();
        // w-1 gets an agent; w-2 goes back to its prompt; the user closes their shell.
        answer(
            d.path(),
            "terminal-list",
            json!({ "terminals": [
                terminal("term_idle", "fleet:w-1", "/trees/w-1", "t1"),
                terminal("term_busy", "fleet:w-2", "/trees/w-2", "t2"),
            ]}),
        );
        answer(
            d.path(),
            "agent-list",
            json!({ "agents": [
                { "paneKey": "t1:l", "agent": "codex", "state": "done" },
                { "paneKey": "t2:l", "agent": "claude", "state": "done" },
            ]}),
        );
        let wait = Duration::from_secs(5);
        let a = tokio::time::timeout(wait, all.next())
            .await
            .unwrap()
            .unwrap();
        let b = tokio::time::timeout(wait, all.next())
            .await
            .unwrap()
            .unwrap();
        // The two answers are two files: a poll between their writes splits the move into two
        // diffs, either way round. One diff's order (closes first) is tested on its own.
        let mut ev: Vec<String> = [a, b]
            .iter()
            .map(|l| serde_json::from_str::<Value>(l).unwrap().to_string())
            .collect();
        ev.sort();
        assert_eq!(
            ev,
            [
                json!({ "event": "pane_agent_detected", "data": { "pane_id": "term_idle" } })
                    .to_string(),
                json!({ "event": "pane_closed", "data": { "pane_id": "term_own" } }).to_string(),
            ]
        );
        let s: Value = serde_json::from_str(
            &tokio::time::timeout(wait, one.next())
                .await
                .unwrap()
                .unwrap(),
        )
        .unwrap();
        assert_eq!(
            s,
            json!({ "event": "pane.agent_status_changed",
                    "data": { "pane_id": "term_busy", "agent": "claude", "agent_status": "done" } })
        );
        // A failed poll ends every subscription, as herdr hanging up does.
        std::fs::remove_file(d.path().join("agent-list.json")).unwrap();
        assert_eq!(tokio::time::timeout(wait, all.next()).await.unwrap(), None);
    }

    #[tokio::test]
    async fn a_failed_wait_after_the_prompt_was_typed_is_not_not_taken() {
        let d = tempfile::tempdir().unwrap();
        let o = stub(d.path());
        three(d.path());
        answer(d.path(), "terminal-send", json!({}));
        // The pane is found once to type into, then Orca refuses the next read.
        then(
            d.path(),
            "terminal-list",
            json!({ "ok": false, "error": { "code": "runtime_unavailable", "message": "gone" } }),
        );
        let e = o
            .call(
                "agent.prompt",
                json!({ "target": "w-2", "text": "ring",
                        "wait": { "until": ["working"], "timeout_ms": 1_000 } }),
            )
            .await
            .unwrap_err();
        assert!(format!("{e:#}").contains("runtime_unavailable"), "{e:#}");
        assert!(
            e.downcast_ref::<NotTaken>().is_none(),
            "typed already: a NotTaken would have the ring typed again"
        );
        let sends = calls(d.path())
            .iter()
            .filter(|c| c[..2] == ["terminal", "send"])
            .count();
        assert_eq!(sends, 1);
    }

    #[tokio::test]
    async fn an_agent_leaving_its_pane_and_a_closed_pane_are_told_once_each() {
        let d = tempfile::tempdir().unwrap();
        let o = stub(d.path());
        three(d.path());
        let mut one = o
            .subscribe(&json!([{ "type": "pane.agent_status_changed", "pane_id": "term_busy" }]))
            .await
            .unwrap();
        let mut all = o
            .subscribe(&json!([{ "type": "pane.closed" }, { "type": "pane.exited" }]))
            .await
            .unwrap();
        // w-2's claude exits to its shell: the pane stays, the agent is gone.
        answer(d.path(), "agent-list", json!({ "agents": [] }));
        let wait = Duration::from_secs(5);
        let got: Value = serde_json::from_str(
            &tokio::time::timeout(wait, one.next())
                .await
                .unwrap()
                .unwrap(),
        )
        .unwrap();
        assert_eq!(
            got,
            json!({ "event": "pane.agent_status_changed",
                    "data": { "pane_id": "term_busy", "agent": null, "agent_status": "unknown" } })
        );
        answer(
            d.path(),
            "terminal-list",
            json!({ "terminals": [terminal("term_busy", "fleet:w-2", "/trees/w-2", "t2")] }),
        );
        let mut closed = Vec::new();
        while closed.len() < 2 {
            let l = tokio::time::timeout(wait, all.next())
                .await
                .unwrap()
                .unwrap();
            closed.push(serde_json::from_str::<Value>(&l).unwrap()["data"]["pane_id"].clone());
        }
        assert_eq!(closed, [json!("term_idle"), json!("term_own")], "each once");
        assert!(
            tokio::time::timeout(Duration::from_millis(300), all.next())
                .await
                .is_err(),
            "no second pane_closed"
        );
    }

    #[tokio::test]
    async fn a_restarted_tmux_servers_percent_zero_is_another_pane() {
        // The last pane closed, the server exited, and a quick spawn got `%0` from a new one
        // within one poll (#724's review, I2).
        let at = |name: &str, status: &'static str, server: u32| {
            Panes::from([(
                "%0".to_string(),
                Pane {
                    name: Some(name.into()),
                    cwd: "/trees/x".into(),
                    kind: Some("claude".into()),
                    status,
                    server,
                },
            )])
        };
        let old = at("w-1", "idle", 100);
        let new = at("w-2", "working", 200);
        let lines = |wants: Vec<Want>| diff(&old, &new, &wants);
        // Asked in this order, told closes first: the old agent goes down before the new one
        // is detected in the same id.
        assert_eq!(
            lines(vec![Want::Detected, Want::Closed]),
            [
                json!({ "event": "pane_closed", "data": { "pane_id": "%0" } }).to_string(),
                json!({ "event": "pane_agent_detected", "data": { "pane_id": "%0" } }).to_string(),
            ]
        );
        assert!(
            lines(vec![Want::Status("%0".into())]).is_empty(),
            "no status of the new pane on the old pane's feed"
        );
        // Same server: one pane, its state moved; nothing closed.
        let moved = at("w-1", "working", 100);
        assert_eq!(
            diff(&old, &moved, &[Want::Closed, Want::Detected]),
            Vec::<String>::new()
        );
        // The old pane's status feed ends.
        let (tx, rx) = watch::channel::<Shot>(Ok(Arc::new(old.clone())));
        let mut feed = Feed {
            rx,
            prev: Arc::new(old.clone()),
            wants: vec![Want::Status("%0".into())],
            queue: VecDeque::new(),
            ended: false,
        };
        tx.send(Ok(Arc::new(new.clone()))).unwrap();
        let wait = Duration::from_secs(5);
        assert_eq!(tokio::time::timeout(wait, feed.next()).await.unwrap(), None);
    }

    #[tokio::test]
    async fn a_closed_pane_ends_its_status_feed_and_is_told_only_as_closed() {
        let d = tempfile::tempdir().unwrap();
        let o = stub(d.path());
        three(d.path());
        let mut one = o
            .subscribe(&json!([{ "type": "pane.agent_status_changed", "pane_id": "term_busy" }]))
            .await
            .unwrap();
        let mut all = o
            .subscribe(&json!([{ "type": "pane.closed" }]))
            .await
            .unwrap();
        // w-2's terminal is closed with its agent in it (#730).
        answer(
            d.path(),
            "terminal-list",
            json!({ "terminals": [
                terminal("term_own", "~", "/home", "t0"),
                terminal("term_idle", "fleet:w-1", "/trees/w-1", "t1"),
            ]}),
        );
        let wait = Duration::from_secs(5);
        assert_eq!(
            tokio::time::timeout(wait, one.next()).await.unwrap(),
            None,
            "no `agent: null` (an agent leaving a pane that stays): the feed ends"
        );
        let closed: Value = serde_json::from_str(
            &tokio::time::timeout(wait, all.next())
                .await
                .unwrap()
                .unwrap(),
        )
        .unwrap();
        assert_eq!(
            closed,
            json!({ "event": "pane_closed", "data": { "pane_id": "term_busy" } })
        );
    }

    #[tokio::test]
    async fn a_tree_orca_did_not_make_gets_its_repo_shown_then_a_terminal() {
        let d = tempfile::tempdir().unwrap();
        let main = d.path().join("main");
        std::fs::create_dir(&main).unwrap();
        let git = |dir: &Path, args: &[&str]| {
            let out = std::process::Command::new("git")
                .args(args)
                .current_dir(dir)
                .output()
                .unwrap();
            assert!(out.status.success(), "{out:?}");
        };
        git(&main, &["init", "-q", "-b", "main"]);
        git(
            &main,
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
        let tree = d.path().join("tree");
        git(
            &main,
            &["worktree", "add", "-q", "-b", "t", tree.to_str().unwrap()],
        );
        let (main, tree) = (
            crate::scan::real(&main.to_string_lossy()),
            crate::scan::real(&tree.to_string_lossy()),
        );
        let o = stub(d.path());
        std::fs::write(
            d.path().join("terminal-create.json"),
            json!({ "ok": false, "error": { "code": "selector_not_found", "message": "x" } })
                .to_string(),
        )
        .unwrap();
        then(
            d.path(),
            "terminal-create",
            json!({ "ok": true, "result": { "terminal": { "handle": "term_1", "processId": 7 } } }),
        );
        answer(d.path(), "repo-add", json!({}));
        answer(d.path(), "repo-set", json!({}));
        let got = o
            .call("workspace.create", json!({ "cwd": tree, "label": "x" }))
            .await
            .unwrap();
        assert_eq!(got["root_pane"]["pane_id"], "term_1");
        assert_eq!(got["workspace"]["workspace_id"], tree.as_str());
        assert_eq!(got["workspace"]["worktree"]["checkout_path"], tree.as_str());
        let (tsel, rsel) = (format!("path:{tree}"), format!("path:{main}"));
        assert_eq!(
            calls(d.path()),
            [
                vec!["terminal", "create", "--worktree", &tsel, "--json"],
                vec!["repo", "add", "--path", &main, "--json"],
                vec![
                    "repo",
                    "set",
                    "--repo",
                    &rsel,
                    "--external-worktree-visibility",
                    "show",
                    "--json"
                ],
                vec!["terminal", "create", "--worktree", &tsel, "--json"],
            ]
        );
        let info = o
            .call("pane.process_info", json!({ "pane_id": "term_1" }))
            .await
            .unwrap();
        assert_eq!(info["process_info"]["shell_pid"], 7);
        // Any other refusal is not retried.
        let d2 = tempfile::tempdir().unwrap();
        let o2 = stub(d2.path());
        let e = o2
            .call("workspace.create", json!({ "cwd": tree }))
            .await
            .unwrap_err();
        assert!(format!("{e:#}").contains("no_stub"), "{e:#}");
        assert_eq!(calls(d2.path()).len(), 1);
    }

    #[tokio::test]
    async fn output_is_waited_for_and_input_is_entered_only_when_asked() {
        let d = tempfile::tempdir().unwrap();
        let o = stub(d.path());
        answer(
            d.path(),
            "terminal-read",
            json!({ "terminal": { "tail": ["$ printf"] } }),
        );
        then(
            d.path(),
            "terminal-read",
            json!({ "ok": true, "result": { "terminal": { "tail": ["$ printf", "42"] } } }),
        );
        let wait = json!({ "pane_id": "term_1", "lines": 80, "timeout_ms": 2_000,
                           "match": { "type": "substring", "value": "42" } });
        o.call("pane.wait_for_output", wait).await.unwrap();
        let reads = calls(d.path());
        assert_eq!(reads.len(), 2, "polled until the marker showed");
        assert_eq!(
            reads[0],
            [
                "terminal",
                "read",
                "--terminal",
                "term_1",
                "--limit",
                "80",
                "--json"
            ]
        );
        let e = o
            .call(
                "pane.wait_for_output",
                json!({ "pane_id": "term_1", "timeout_ms": 30,
                        "match": { "type": "substring", "value": "nope" } }),
            )
            .await
            .unwrap_err();
        assert!(format!("{e:#}").contains("timeout"), "{e:#}");
        answer(d.path(), "terminal-send", json!({}));
        o.call(
            "pane.send_input",
            json!({ "pane_id": "term_1", "text": "x", "keys": ["enter"] }),
        )
        .await
        .unwrap();
        o.call(
            "pane.send_input",
            json!({ "pane_id": "term_1", "text": "y", "keys": [] }),
        )
        .await
        .unwrap();
        let c = calls(d.path());
        assert_eq!(
            c[c.len() - 2],
            [
                "terminal",
                "send",
                "--terminal",
                "term_1",
                "--text",
                "x",
                "--enter",
                "--json"
            ]
        );
        assert_eq!(
            c[c.len() - 1],
            [
                "terminal",
                "send",
                "--terminal",
                "term_1",
                "--text",
                "y",
                "--json"
            ]
        );
    }

    #[tokio::test]
    async fn a_screen_read_by_agent_and_a_tree_removed_by_its_workspace() {
        let d = tempfile::tempdir().unwrap();
        let o = stub(d.path());
        three(d.path());
        answer(
            d.path(),
            "terminal-read",
            json!({ "terminal": { "tail": ["a", "b"] } }),
        );
        let r = o
            .call(
                "agent.read",
                json!({ "target": "w-2", "source": "visible" }),
            )
            .await
            .unwrap();
        assert_eq!(r, json!({ "read": { "text": "a\nb" } }));
        assert!(calls(d.path()).contains(&vec![
            "terminal".to_string(),
            "read".into(),
            "--terminal".into(),
            "term_busy".into(),
            "--screen".into(),
            "--json".into(),
        ]));
        answer(d.path(), "worktree-rm", json!({}));
        o.call(
            "worktree.remove",
            json!({ "workspace_id": "/ws/r/w-1", "force": true }),
        )
        .await
        .unwrap();
        assert_eq!(
            calls(d.path()).last().unwrap(),
            &[
                "worktree",
                "rm",
                "--worktree",
                "path:/ws/r/w-1",
                "--force",
                "--json"
            ]
        );
    }

    #[test]
    fn herdr_needs_its_socket_and_orca_none() {
        use crate::setup::MuxKind;
        assert!(matches!(
            for_host(MuxKind::Orca, None, "i", "s", Path::new("/d")).unwrap(),
            Mux::Orca(_)
        ));
        // A host started in a herdr pane has a socket in its env: Orca still wins.
        assert!(matches!(
            for_host(MuxKind::Orca, Some("/s".into()), "i", "s", Path::new("/d")).unwrap(),
            Mux::Orca(_)
        ));
        assert_eq!(
            for_host(MuxKind::Herdr, Some("/s".into()), "i", "s", Path::new("/d")).unwrap(),
            Mux::herdr("/s")
        );
        let e = for_host(MuxKind::Herdr, None, "i", "s", Path::new("/d")).unwrap_err();
        assert!(format!("{e:#}").contains("mux = \"orca\""), "{e:#}");
    }

    #[test]
    fn tmux_needs_no_socket_is_told_its_instance_and_its_window_takes_its_panes() {
        use crate::setup::MuxKind;
        let m = for_host(
            MuxKind::Tmux,
            Some("/s".into()),
            "inst",
            "sess",
            Path::new("/d"),
        )
        .unwrap();
        assert!(
            matches!(m, Mux::Tmux(_)),
            "a herdr socket in the env does not win"
        );
        assert_eq!(m.told_instance(), Some("inst"));
        assert!(m.workspace_close_closes_panes());
        assert!(
            m.describe().starts_with("tmux=agent-fleet-inst/"),
            "{}",
            m.describe()
        );
        let d = tempfile::tempdir().unwrap();
        let app = for_host(
            MuxKind::HerdrApp,
            Some("/core.sock".into()),
            "inst",
            "sess",
            d.path(),
        )
        .unwrap();
        assert!(matches!(app, Mux::HerdrApp(_)));
        assert_eq!(app.told_instance(), Some("inst"));
        assert!(app.workspace_close_closes_panes());
        assert!(!app.reads_herdr_ground());
        assert_eq!(app.describe(), "herdr-app=/core.sock");
        let e = for_host(MuxKind::HerdrApp, None, "inst", "sess", d.path()).unwrap_err();
        assert!(format!("{e:#}").contains("core_socket"), "{e:#}");
        let orca = Mux::orca("orca", "i");
        assert_eq!(orca.told_instance(), Some("i"));
        assert!(!orca.workspace_close_closes_panes());
        let herdr = Mux::herdr("/s");
        assert_eq!(herdr.told_instance(), None);
        // Only the fleet's own tmux server holds a pane: none listed yet, so none.
        let procs =
            crate::scan::tests::procs(&[(1, 0, 1, "tmux"), (2, 1, 2, "zsh"), (3, 2, 2, "claude")]);
        assert!(
            !m.holds(&procs, 3),
            "a person's own tmux is not the fleet's"
        );
        assert!(!herdr.holds(&procs, 3));
        assert!(herdr.workspace_close_closes_panes());
    }

    /// Against the Orca runtime on this machine (`orca serve` or the app):
    /// `cargo test orca_live -- --ignored`. Makes a throwaway repo, an Orca worktree and a
    /// terminal in it, types into it, reads it, names it, closes it and removes the tree.
    #[tokio::test]
    #[ignore]
    async fn orca_live() {
        let d = tempfile::tempdir().unwrap();
        let repo = d.path().join("live");
        std::fs::create_dir(&repo).unwrap();
        let git = |args: &[&str]| {
            assert!(
                std::process::Command::new("git")
                    .args(args)
                    .current_dir(&repo)
                    .output()
                    .unwrap()
                    .status
                    .success()
            )
        };
        git(&["init", "-q", "-b", "main"]);
        git(&[
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@t",
            "commit",
            "-q",
            "--allow-empty",
            "-m",
            "i",
        ]);
        let repo = crate::scan::real(&repo.to_string_lossy());
        let Mux::Orca(o) = Mux::orca(ORCA_BIN, "live") else {
            unreachable!()
        };
        o.call("ping", json!({})).await.unwrap();
        let branch = format!("fleet-live-{}", std::process::id());
        let made = o
            .call(
                "worktree.create",
                json!({ "cwd": repo, "branch": branch, "base": "main" }),
            )
            .await
            .unwrap();
        let pane = made["root_pane"]["pane_id"].as_str().unwrap().to_string();
        let tree = made["worktree"]["path"].as_str().unwrap().to_string();
        let shell = o
            .call("pane.process_info", json!({ "pane_id": pane }))
            .await
            .unwrap();
        assert!(shell["process_info"]["shell_pid"].as_u64().unwrap() > 1);
        o.call(
            "pane.send_input",
            json!({ "pane_id": pane, "text": "printf '%s\\n' $((40 + 2))", "keys": ["enter"] }),
        )
        .await
        .unwrap();
        o.call(
            "pane.wait_for_output",
            json!({ "pane_id": pane, "match": { "type": "substring", "value": "42" }, "timeout_ms": 10_000 }),
        )
        .await
        .unwrap();
        let screen = o
            .call("pane.read", json!({ "pane_id": pane }))
            .await
            .unwrap();
        assert!(
            screen["read"]["text"].as_str().unwrap().contains("42"),
            "{screen}"
        );
        o.call("agent.rename", json!({ "target": pane, "name": "live-1" }))
            .await
            .unwrap();
        let got = o
            .call("agent.get", json!({ "target": "live-1" }))
            .await
            .unwrap();
        assert_eq!(got["agent"]["pane_id"], pane.as_str());
        assert_eq!(got["agent"]["cwd"], tree.as_str());
        assert!(
            crate::host::running_agent(&got).is_none(),
            "a shell, no agent"
        );
        let mut closed = o
            .subscribe(&json!([{ "type": "pane.closed" }]))
            .await
            .unwrap();
        o.call("pane.close", json!({ "pane_id": pane }))
            .await
            .unwrap();
        let ev = tokio::time::timeout(Duration::from_secs(10), closed.next())
            .await
            .unwrap()
            .unwrap();
        assert!(ev.contains(&pane), "{ev}");
        let sel = format!("path:{tree}");
        o.run(&[
            "worktree",
            "rm",
            "--worktree",
            &sel,
            "--force",
            "--delete-branch",
        ])
        .await
        .unwrap();
    }
}
