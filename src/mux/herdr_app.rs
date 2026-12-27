//! Herdr App's herdr-core behind the multiplexer port (`mux.rs`): herdr's vocabulary translated
//! into Core JSON-RPC. One host, no adapter service, no second hub.

use std::collections::{BTreeMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, Lines};
use tokio::net::UnixStream;
use tokio::net::unix::{OwnedReadHalf, OwnedWriteHalf};

pub(super) mod view;

use super::{
    CALL_TIMEOUT, HERDR_PROTOCOL, NotTaken, WAIT_POLL, Want, acted, core_terminal_address, wants_of,
};

/// One terminal's last screen; `None` in it: it could not be read.
type Screen = tokio::sync::Mutex<Option<(tokio::time::Instant, Option<String>)>>;

/// How often the screen of an agent that reports nothing is read.
const SCREEN_EVERY: Duration = Duration::from_secs(2);

/// A worktree this backend made, keyed by its path. Unlike herdr, Core has no worktree
/// inventory of its own, so this small local map is the durable proof `worktree.remove` needs
/// after the host restarts.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
struct Tree {
    /// The terminal (`workspace_id`) opened in it; `None` once Core gave that address to a
    /// later one, which it may after a restart.
    pane: Option<String>,
    repo: String,
    path: String,
    branch: String,
    #[serde(default)]
    label: String,
}

/// Herdr App's herdr-core. It owns only live local terminals carrying this instance's
/// `fleet.instance` label; every fleet fact herdr tracks natively is a `fleet.*` label or
/// Core's own status report.
pub struct HerdrApp {
    socket: PathBuf,
    instance: String,
    session: String,
    app: PathBuf,
    trees_file: PathBuf,
    trees: Mutex<BTreeMap<String, Tree>>,
    /// The last screen read of each silent terminal, and when.
    screens: Mutex<BTreeMap<String, Arc<Screen>>>,
}

impl std::fmt::Debug for HerdrApp {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HerdrApp")
            .field("socket", &self.socket)
            .field("instance", &self.instance)
            .finish()
    }
}

/// `t` is one of this fleet's live local terminals. A mirrored terminal (`machine/t7`) is
/// never this host's to close, rename or count.
fn scoped(t: &Value, instance: &str) -> bool {
    t["address"].as_str().is_some_and(|a| !a.contains('/'))
        && t["state"].as_str() == Some("live")
        && t["labels"]["fleet.instance"].as_str() == Some(instance)
}

/// A kept terminal whose holder was lost is live in Core's words, but this fleet's pane ended
/// with that program. `spawn_pending` has no pid yet.
fn lost(t: &Value) -> bool {
    t["pid"].is_null() && t["reason"].as_str().is_some_and(|r| r != "spawn_pending")
}

/// `scoped`, and its program still there: what counts as a pane. A lost one is only closed.
fn owned(t: &Value, instance: &str) -> bool {
    scoped(t, instance) && !lost(t)
}

/// The terminal list of an answer or a snapshot. An answer without one says nothing, and is
/// never read as an empty list.
fn terminals<'a>(method: &str, v: &'a Value) -> Result<&'a Vec<Value>> {
    let list = v["terminals"]
        .as_array()
        .with_context(|| format!("core {method}: unreadable answer: no terminal list"))?;
    // An entry left out as not ours would be proof that its pane is gone.
    if list
        .iter()
        .any(|t| !t["state"].is_string() || !t["labels"].is_object())
    {
        bail!("core {method}: unreadable answer: a terminal without a state or labels");
    }
    Ok(list)
}

/// What the program itself reported: its root 7501 record, else a blocked child record (a
/// startup trust dialog can precede the agent's own root report).
fn reported(t: &Value) -> Option<&Value> {
    if t["status"].is_object() {
        return Some(&t["status"]);
    }
    t["records"]
        .as_object()?
        .values()
        .find(|s| s["state"].as_str() == Some("blocked"))
}

/// The status: the program's own report, else what its screen says (`seen`, set by
/// [`HerdrApp::seen`]).
fn active_status(t: &Value) -> Option<&Value> {
    reported(t).or_else(|| Some(&t["seen"]).filter(|s| s.is_object()))
}

/// The program of an agent that reports nothing and whose screen tells its state: the fleet
/// reads it there, as on tmux.
fn read_off_screen(t: &Value) -> Option<&str> {
    if reported(t).is_some() || t["labels"]["fleet.shell"].as_str() == Some("setup") {
        return None;
    }
    let kind = t["labels"]["fleet.kind"].as_str()?;
    crate::program::screen::readable()
        .any(|k| k == kind)
        .then_some(kind)
}

fn status_word(t: &Value) -> &str {
    active_status(t)
        .and_then(|s| s["state"].as_str())
        .unwrap_or("unknown")
}

fn status_app(t: &Value) -> Option<&str> {
    active_status(t)?["app"]
        .as_str()
        .filter(|a| !a.is_empty())
        .or_else(|| t["labels"]["fleet.kind"].as_str().filter(|k| !k.is_empty()))
        .or_else(|| t["foreground"]["name"].as_str().filter(|n| !n.is_empty()))
}

/// The herdr `agent` record of a Core terminal. Core's terminal is both pane and workspace:
/// there is no second window or adapter object to close.
fn info(t: &Value) -> Value {
    let agent = status_app(t).filter(|_| active_status(t).is_some());
    json!({
        "pane_id": t["address"],
        "workspace_id": t["address"],
        "cwd": t["cwd"],
        "foreground_cwd": t["foreground"]["cwd"].as_str().unwrap_or_else(|| t["cwd"].as_str().unwrap_or_default()),
        "name": t["labels"]["fleet.name"].as_str().filter(|n| !n.is_empty()),
        "agent": agent,
        "agent_status": status_word(t),
    })
}

fn error_text(method: &str, err: &Value) -> String {
    let kind = err["data"]["kind"].as_str().unwrap_or("error");
    // Every Core call this backend makes after `terminal.run` is about one terminal: its
    // `not_found` is herdr's pane vocabulary, not a new kind the host would have to learn.
    let kind = if kind == "not_found" {
        "pane_not_found"
    } else {
        kind
    };
    let message = err["message"]
        .as_str()
        .unwrap_or_else(|| err.as_str().unwrap_or_default());
    format!("core {method}: {kind}: {message}")
}

fn refusal(method: &str, err: &Value) -> anyhow::Error {
    match err["data"]["kind"].as_str() {
        // Only Core's named refusals, and JSON-RPC's own for a request it could not read, prove
        // nothing was done: the `NotTaken` the host may retry. `internal`, `cancelled`,
        // `unavailable` and a kind this build does not know may follow an action.
        Some("unavailable")
            if method == "terminal.send"
                && err["data"]["hint"]
                    .as_str()
                    .is_some_and(|h| h.starts_with("nothing was typed")) =>
        {
            NotTaken(error_text(method, err)).into()
        }
        Some(
            "not_found" | "machine_unknown" | "finished" | "blocked" | "status_mismatch"
            | "invalid_params" | "config" | "denied",
        ) => NotTaken(error_text(method, err)).into(),
        None if matches!(err["code"].as_i64(), Some(-32700 | -32602..=-32600)) => {
            NotTaken(error_text(method, err)).into()
        }
        _ => anyhow::anyhow!(error_text(method, err)),
    }
}

/// The address of the terminal `terminal.run` answered with.
fn address_of(t: &Value) -> Result<String> {
    t["address"]
        .as_str()
        .map(str::to_string)
        .context("core terminal.run: unreadable answer: no address")
}

fn read_text(read: &Value) -> Result<&str> {
    read["text"]
        .as_str()
        .context("core terminal.read: unreadable answer: no text")
}

/// Apply one Core terminal event to a whole terminal record, as Core's own mirror does.
fn apply_event(record: &mut Value, kind: &str, data: &Value) {
    let set = |record: &mut Value, keys: &[&str]| {
        for k in keys {
            record[*k] = data[*k].clone();
        }
    };
    match kind {
        "finished" | "lost" => {
            record["state"] = if kind == "lost" { "live" } else { "finished" }.into();
            if kind == "lost" {
                record["pid"] = Value::Null;
            }
            set(record, &["reason", "exit_code", "signal", "finished_ms"]);
            if let Some(r) = record.as_object_mut() {
                r.remove("foreground");
            }
        }
        "status" => set(record, &["status", "records", "reported", "status_ms"]),
        "turn" => set(record, &["turn"]),
        "title" => set(record, &["title"]),
        // An event without them says nothing of them.
        "labels" if data["labels"].is_object() => set(record, &["labels"]),
        "keep" => set(record, &["keep"]),
        "size" => set(record, &["cols", "rows"]),
        "foreground" => record["foreground"] = data.clone(),
        _ => {}
    }
}

/// One direct Core subscription, translated into the event spelling herdr sends. Every host
/// subscription is small, so each gets its own Core socket; there is no adapter-wide broker.
pub struct CoreFeed {
    lines: Lines<BufReader<OwnedReadHalf>>,
    _wr: OwnedWriteHalf,
    instance: String,
    terms: BTreeMap<String, Value>,
    wants: Vec<Want>,
    queue: VecDeque<String>,
    floor: u64,
    ended: bool,
    app: Arc<HerdrApp>,
    /// When the screens of the agents that report nothing are read again: Core pushes no
    /// event for them.
    look: tokio::time::Interval,
}

impl CoreFeed {
    fn new(
        lines: Lines<BufReader<OwnedReadHalf>>,
        wr: OwnedWriteHalf,
        app: Arc<HerdrApp>,
        snapshot: Value,
        wants: Vec<Want>,
    ) -> Self {
        let instance = app.instance.clone();
        let mut look = tokio::time::interval(SCREEN_EVERY);
        look.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        let mut terms = BTreeMap::new();
        for t in snapshot["terminals"].as_array().into_iter().flatten() {
            if owned(t, &instance)
                && let Some(a) = t["address"].as_str()
            {
                terms.insert(a.to_string(), t.clone());
            }
        }
        let ended = wants
            .iter()
            .any(|w| matches!(w, Want::Status(pane) if !terms.contains_key(pane)));
        Self {
            lines,
            _wr: wr,
            instance,
            terms,
            wants,
            queue: VecDeque::new(),
            floor: snapshot["seq"].as_u64().unwrap_or(0),
            ended,
            app,
            look,
        }
    }

    fn matches(&self, event: &str, data: &Value) -> bool {
        self.wants.iter().any(|w| match w {
            Want::Detected => event == "pane.agent_detected",
            Want::Closed => event == "pane.closed",
            Want::Status(pane) => {
                event == "pane.agent_status_changed" && data["pane_id"].as_str() == Some(pane)
            }
        })
    }

    fn emit(&mut self, event: &str, data: Value) {
        if self.matches(event, &data) {
            let wire = if event == "pane.agent_status_changed" {
                event.to_string()
            } else {
                event.replace('.', "_")
            };
            self.queue
                .push_back(json!({ "event": wire, "data": data }).to_string());
        }
    }

    /// Replace `key`'s record, emitting the same lifecycle facts the Python prototype's
    /// bridge did: a new agent is detected, a status or agent change is reported, and a
    /// terminal leaving scope is closed.
    fn update(&mut self, key: &str, t: Option<Value>) {
        let prev = self.terms.remove(key);
        if !t.as_ref().is_some_and(|t| owned(t, &self.instance)) {
            if prev.is_some() {
                self.emit("pane.closed", json!({ "pane_id": key }));
            }
            return;
        }
        let mut t = t.unwrap();
        // A record from Core carries no screen verdict: the last one stands until the next.
        if read_off_screen(&t).is_some()
            && t.get("seen").is_none()
            && let Some(seen) = prev.as_ref().and_then(|p| p.get("seen"))
        {
            t["seen"] = seen.clone();
        }
        let before = prev.as_ref().map(info);
        self.terms.insert(key.to_string(), t.clone());
        let now = info(&t);
        if !now["agent"].is_null()
            && before
                .as_ref()
                .map(|b| (b["agent"].clone(), b["name"].clone()))
                != Some((now["agent"].clone(), now["name"].clone()))
        {
            self.emit("pane.agent_detected", now.clone());
        }
        if before
            .as_ref()
            .map(|b| (b["agent"].clone(), b["agent_status"].clone()))
            != Some((now["agent"].clone(), now["agent_status"].clone()))
        {
            self.emit("pane.agent_status_changed", now);
        }
    }

    fn event(&mut self, params: &Value) {
        let seq = params["seq"].as_u64().unwrap_or(0);
        if seq <= self.floor {
            return;
        }
        let Some(key) = params["terminal"].as_str().map(str::to_string) else {
            return;
        };
        let kind = params["type"].as_str().unwrap_or_default();
        let data = &params["data"];
        match kind {
            "created" | "restarted" => self.update(&key, Some(data.clone())),
            "removed" | "finished" | "lost" => self.update(&key, None),
            "labels" if data["record"].is_object() => {
                self.update(&key, Some(data["record"].clone()))
            }
            "status" | "labels" | "foreground" | "turn" | "title" | "keep" | "size" => {
                if let Some(t) = self.terms.get(&key).cloned() {
                    let mut t = t;
                    apply_event(&mut t, kind, data);
                    self.update(&key, Some(t));
                }
            }
            _ => {}
        }
    }

    /// `false`: the resync could not be read, so the feed ends and the host subscribes anew.
    fn missed(&mut self, params: &Value) -> bool {
        let Ok(listed) = terminals("missed", params) else {
            return false;
        };
        self.floor = params["seq"].as_u64().unwrap_or(self.floor);
        let mut fresh = BTreeMap::new();
        for t in listed {
            if owned(t, &self.instance)
                && let Some(a) = t["address"].as_str()
            {
                fresh.insert(a.to_string(), t.clone());
            }
        }
        let keys: Vec<String> = self
            .terms
            .keys()
            .chain(fresh.keys())
            .cloned()
            .collect::<std::collections::BTreeSet<_>>()
            .into_iter()
            .collect();
        for key in keys {
            self.update(&key, fresh.get(&key).cloned());
        }
        true
    }

    async fn read_screens(&mut self) {
        let silent: Vec<String> = self
            .terms
            .iter()
            .filter(|(_, t)| read_off_screen(t).is_some())
            .map(|(k, _)| k.clone())
            .collect();
        for key in silent {
            let Some(t) = self.terms.get(&key).cloned() else {
                continue;
            };
            // A read that hangs is left for the next look: events wait behind this one.
            let look = self.app.seen_within(t.clone(), SCREEN_EVERY / 2);
            let Ok(seen) = tokio::time::timeout(SCREEN_EVERY, look).await else {
                continue;
            };
            if seen != t {
                self.update(&key, Some(seen));
            }
        }
    }

    /// The next herdr event line; `None` when Core hung up, or once a per-pane watch's pane is
    /// gone and its close was told (`mux::Feed`'s rule).
    pub async fn next(&mut self) -> Option<String> {
        loop {
            if let Some(line) = self.queue.pop_front() {
                return Some(line);
            }
            if self.ended {
                return None;
            }
            let line = tokio::select! {
                line = self.lines.next_line() => line.ok()??,
                _ = self.look.tick() => {
                    self.read_screens().await;
                    continue;
                }
            };
            let Ok(ev) = serde_json::from_str::<Value>(&line) else {
                continue;
            };
            match ev["method"].as_str() {
                Some("event") => self.event(&ev["params"]),
                Some("missed") => {
                    if !self.missed(&ev["params"]) {
                        return None;
                    }
                }
                _ => continue,
            }
            self.ended = self
                .wants
                .iter()
                .any(|w| matches!(w, Want::Status(pane) if !self.terms.contains_key(pane)));
        }
    }
}

impl HerdrApp {
    /// Core at `socket`; `trees_file` is the instance-local durable worktree map.
    pub fn new(
        socket: impl Into<PathBuf>,
        instance: &str,
        session: &str,
        trees_file: impl Into<PathBuf>,
    ) -> Result<Self> {
        Self::with_app(
            socket,
            instance,
            session,
            trees_file,
            PathBuf::from("herdr-app"),
        )
    }

    fn with_app(
        socket: impl Into<PathBuf>,
        instance: &str,
        session: &str,
        trees_file: impl Into<PathBuf>,
        app: PathBuf,
    ) -> Result<Self> {
        let trees_file = trees_file.into();
        let trees = match std::fs::read_to_string(&trees_file) {
            Ok(src) => serde_json::from_str(&src)
                .with_context(|| format!("read {}", trees_file.display()))?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => BTreeMap::new(),
            Err(e) => return Err(e).with_context(|| format!("read {}", trees_file.display())),
        };
        Ok(Self {
            socket: socket.into(),
            instance: instance.to_string(),
            session: session.to_string(),
            app,
            trees_file,
            trees: Mutex::new(trees),
            screens: Mutex::default(),
        })
    }

    /// Core at `socket`, to look at `instance`'s terminals only: no worktree map is read.
    fn reader(socket: impl Into<PathBuf>, instance: &str) -> Self {
        HerdrApp {
            socket: socket.into(),
            instance: instance.to_string(),
            session: String::new(),
            app: PathBuf::new(),
            trees_file: PathBuf::new(),
            trees: Mutex::default(),
            screens: Mutex::default(),
        }
    }

    #[cfg(test)]
    fn for_test(
        socket: impl Into<PathBuf>,
        instance: &str,
        session: &str,
        trees_file: impl Into<PathBuf>,
        app: PathBuf,
    ) -> Arc<Self> {
        Arc::new(Self::with_app(socket, instance, session, trees_file, app).unwrap())
    }

    /// `herdr-app=<socket>`, for the host's start line.
    pub fn describe(&self) -> String {
        self.socket.display().to_string()
    }

    /// The fleet instance a pane's CLI is told explicitly; Core's `HC_TERMINAL_ID` is not
    /// herdr's pane identity and the agent never keeps Core's socket.
    pub fn told_instance(&self) -> &str {
        &self.instance
    }

    /// Whether `pid` inherited this backend's herdr-shaped pane marker. The shell wrapper sets
    /// `HERDR_SESSION`/`HERDR_PANE_ID` for attribution but unsets every Core socket variable.
    pub fn holds(&self, _procs: &crate::scan::Procs, pid: u32) -> bool {
        crate::scan::env_mark(pid)
            .and_then(|m| m.pane)
            .is_some_and(|(session, pane)| session == self.session && core_terminal_address(&pane))
    }

    async fn connect(&self) -> Result<UnixStream> {
        Ok(UnixStream::connect(&self.socket).await.map_err(|e| {
            NotTaken(format!(
                "connect herdr-core at {}: {e}",
                self.socket.display()
            ))
        })?)
    }

    /// One Core request on a fresh plain JSON-lines connection. For `events.subscribe` the
    /// connection stays open and is returned to the caller.
    async fn rpc_stream(
        &self,
        method: &str,
        params: Value,
    ) -> Result<(Value, Lines<BufReader<OwnedReadHalf>>, OwnedWriteHalf)> {
        let stream = self.connect().await?;
        let (rd, mut wr) = stream.into_split();
        let req = json!({ "jsonrpc": "2.0", "id": "fleet", "method": method, "params": params });
        wr.write_all(format!("{req}\n").as_bytes()).await?;
        let mut lines = BufReader::new(rd).lines();
        let line = tokio::time::timeout(CALL_TIMEOUT, lines.next_line())
            .await
            .with_context(|| format!("core {method}: no answer in {CALL_TIMEOUT:?}"))?
            .with_context(|| format!("core {method}: read the answer"))?
            .with_context(|| format!("core closed the connection on {method}"))?;
        let mut res: Value = serde_json::from_str(&line)
            .with_context(|| format!("core {method}: unreadable answer"))?;
        if let Some(err) = res.get("error") {
            return Err(refusal(method, err));
        }
        let result = res
            .get_mut("result")
            .with_context(|| format!("core {method}: unreadable answer: no result"))?
            .take();
        Ok((result, lines, wr))
    }

    async fn rpc(&self, method: &str, params: Value) -> Result<Value> {
        Ok(self.rpc_stream(method, params).await?.0)
    }

    /// Which run of Core answers: its identity and process, which a restart changes.
    pub(super) async fn server(&self) -> Result<String> {
        let status = self.rpc("server.status", json!({})).await?;
        match (status["core"]["id"].as_str(), status["pid"].as_u64()) {
            (Some(id), Some(pid)) => Ok(format!("{id} {pid}")),
            _ => bail!("core server.status: no core id and pid in the answer"),
        }
    }

    /// Whether Core lists `pane` as one of this fleet's live terminals.
    pub(super) async fn lists(&self, pane: &str) -> Result<bool> {
        Ok(self
            .inventory()
            .await?
            .iter()
            .any(|t| t["address"].as_str() == Some(pane)))
    }

    async fn screen(&self, address: &str) -> Result<String> {
        let read = self
            .rpc("terminal.read", json!({ "terminal": address, "lines": 0 }))
            .await?;
        Ok(read_text(&read)?.to_string())
    }

    /// `t` with the screen's verdict, where its program reports none. A screen that cannot be
    /// read is `unknown`.
    async fn seen(&self, t: Value) -> Value {
        self.seen_within(t, WAIT_POLL).await
    }

    /// `seen`, taking a screen that anyone read less than `age` ago: every feed and every wait
    /// looks at every silent agent, and Core is read once for all of them.
    async fn seen_within(&self, mut t: Value, age: Duration) -> Value {
        let Some(kind) = read_off_screen(&t).map(str::to_string) else {
            return t;
        };
        let address = t["address"].as_str().unwrap_or_default().to_string();
        let slot = {
            let mut screens = self.screens.lock().unwrap();
            screens.entry(address.clone()).or_default().clone()
        };
        // Whoever comes while it is read waits for that read.
        let mut last = slot.lock().await;
        let screen = match &*last {
            Some((at, screen)) if at.elapsed() < age => screen.clone(),
            _ => {
                let screen = self.screen(&address).await.ok();
                *last = Some((tokio::time::Instant::now(), screen.clone()));
                screen
            }
        };
        let state = screen.map_or("unknown", |s| {
            crate::program::screen::word_on_screen(&kind, &s)
        });
        t["seen"] = json!({ "state": state, "app": kind });
        t
    }

    /// This fleet's terminals, lost ones included: what a close may name.
    async fn kept(&self) -> Result<Vec<Value>> {
        let labels = json!({ "fleet.instance": self.instance });
        let list = self
            .rpc("terminal.list", json!({ "labels": labels }))
            .await?;
        Ok(terminals("terminal.list", &list)?
            .iter()
            .filter(|t| scoped(t, &self.instance))
            .cloned()
            .collect())
    }

    async fn inventory(&self) -> Result<Vec<Value>> {
        Ok(self
            .kept()
            .await?
            .into_iter()
            .filter(|t| !lost(t))
            .collect())
    }

    async fn terminal(&self, target: &str) -> Result<Value> {
        Self::one(self.inventory().await?, target)
    }

    fn one(terms: Vec<Value>, target: &str) -> Result<Value> {
        let found: Vec<Value> = terms
            .into_iter()
            .filter(|t| {
                t["address"].as_str() == Some(target)
                    || t["labels"]["fleet.name"].as_str() == Some(target)
            })
            .collect();
        match found.as_slice() {
            [t] => Ok(t.clone()),
            [] => Err(NotTaken(format!("pane_not_found: no fleet terminal {target:?}")).into()),
            _ => Err(NotTaken(format!(
                "invalid_params: {target:?} names more than one terminal"
            ))
            .into()),
        }
    }

    fn check_name(&self, terms: &[Value], pane: &str, name: &str) -> Result<()> {
        let valid = name
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_alphanumeric())
            && name
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-'))
            && !core_terminal_address(name)
            && name != "operator";
        if !valid {
            return Err(NotTaken(format!(
                "invalid_params: {name:?} is invalid, `operator`, or a possible Core terminal address"
            ))
            .into());
        }
        if terms.iter().any(|t| {
            t["address"].as_str() == Some(name)
                || (t["address"].as_str() != Some(pane)
                    && t["labels"]["fleet.name"].as_str() == Some(name))
        }) {
            return Err(NotTaken(format!(
                "invalid_params: a fleet terminal is already named {name:?}"
            ))
            .into());
        }
        Ok(())
    }

    /// The active local Herdr App space. Core intentionally knows no spaces; the app's control
    /// CLI is the only public way to read the window's active one.
    async fn app_space(&self) -> Result<String> {
        let mut cmd = tokio::process::Command::new(&self.app);
        cmd.arg("ls")
            .stdin(std::process::Stdio::null())
            .kill_on_drop(true);
        let out = match tokio::time::timeout(CALL_TIMEOUT, cmd.output()).await {
            // This still runs before `terminal.run`: its failure proves nothing was launched.
            Err(_) => {
                return Err(
                    NotTaken(format!("herdr-app ls: no answer in {CALL_TIMEOUT:?}")).into(),
                );
            }
            Ok(out) => out.map_err(|e| NotTaken(format!("run {}: {e}", self.app.display())))?,
        };
        if !out.status.success() {
            return Err(NotTaken(format!(
                "herdr-app ls: {}",
                String::from_utf8_lossy(&out.stderr).trim()
            ))
            .into());
        }
        let v: Value = serde_json::from_slice(&out.stdout)
            .map_err(|e| NotTaken(format!("herdr-app ls: unreadable answer: {e}")))?;
        v["spaces"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|s| s["active"] == json!(true) && s["machine"].is_null())
            .and_then(|s| s["id"].as_str())
            .map(str::to_string)
            .ok_or_else(|| NotTaken("select a local space in Herdr App first".to_string()).into())
    }

    /// A setup shell in `cwd`, labeled as this fleet's. The shell shim copies Core's terminal
    /// id into herdr's pane attribution marker, then removes every Core socket variable before
    /// the shell — and later the agent — starts. It is not `HERDR_ENV`: with no herdr socket to
    /// answer `agent.get`, the pane's fleet CLI uses its explicit `AGENT_FLEET_*` identity, as
    /// Orca's and tmux's do. PATH is inherited unchanged and `GIT_ALLOW_PROTOCOL` is never set
    /// here (the prototype's M1/M2).
    async fn launch(&self, cwd: &str, extra: &[(&str, &str)]) -> Result<Value> {
        let mut labels = json!({
            "fleet.instance": self.instance,
            "herdr.space": self.app_space().await?,
        });
        for (k, v) in extra {
            labels[*k] = json!(v);
        }
        let script = format!(
            "export HERDR_PANE_ID=\"$HC_TERMINAL_ID\"\nexport HERDR_SESSION={}\nunset HC_SOCKET HC_TERMINAL_SOCKET HC_TERMINAL_ID HC_SESSION HERDR_SOCKET_PATH HERDR_ENV\nexec \"$@\"",
            crate::cmdline::sh_quote(&self.session)
        );
        let made = self
            .rpc(
                "terminal.run",
                json!({
                    "argv": ["/bin/sh", "-c", script, "fleet", "/bin/sh", "-i"],
                    "cwd": cwd,
                    "labels": labels,
                    "no_parent": true,
                    "no_notify": true,
                    "rm": true,
                }),
            )
            .await?;
        Ok(made)
    }

    /// `pane` is a new terminal: an older record naming it keeps its tree and loses the address.
    /// In memory; `true`: a record changed, and the caller saves or takes the terminal back.
    fn detach(&self, pane: &str) -> bool {
        let mut stale = false;
        for t in self.trees.lock().unwrap().values_mut() {
            if t.pane.as_deref() == Some(pane) {
                t.pane = None;
                stale = true;
            }
        }
        stale
    }

    fn save_trees(&self) -> Result<()> {
        let trees = self.trees.lock().unwrap();
        let tmp = self.trees_file.with_extension("tmp");
        if let Some(parent) = self.trees_file.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(&tmp, serde_json::to_string_pretty(&*trees)?)?;
        std::fs::rename(&tmp, &self.trees_file)?;
        Ok(())
    }

    /// `<checkout>/.worktree/<branch>` by plain git, never a Core or app worktree feature. The
    /// checkout must be the main one and `.worktree/` must already be ignored; this backend does
    /// not edit the repository's ignore policy for the user.
    async fn new_tree(&self, repo: &str, branch: &str, base: &str) -> Result<(String, String)> {
        let checkout = Path::new(repo);
        let root = crate::git::text(checkout, &["rev-parse", "--show-toplevel"])
            .await?
            .trim()
            .to_string();
        if crate::scan::real(&root) != crate::scan::real(repo) {
            return Err(NotTaken(
                "invalid_params: worktree creation requires the main checkout".into(),
            )
            .into());
        }
        let common = crate::git::text(
            checkout,
            &["rev-parse", "--path-format=absolute", "--git-common-dir"],
        )
        .await?
        .trim()
        .to_string();
        if crate::scan::real(&common) != crate::scan::real(&format!("{root}/.git")) {
            return Err(NotTaken(
                "invalid_params: worktree creation requires the main checkout".into(),
            )
            .into());
        }
        crate::git::text(checkout, &["check-ref-format", "--branch", branch]).await?;
        let base = if base.is_empty() { "HEAD" } else { base };
        let object = format!("{base}^{{commit}}");
        let sha = crate::git::text(
            checkout,
            &["rev-parse", "--verify", "--end-of-options", &object],
        )
        .await?
        .trim()
        .to_string();
        if branch.starts_with(['/', '.'])
            || branch
                .split('/')
                .any(|p| p.is_empty() || p == "." || p == "..")
        {
            return Err(NotTaken(format!("invalid_params: unsafe branch name {branch:?}")).into());
        }
        crate::git::text(checkout, &["check-ignore", ".worktree/"])
            .await
            .map_err(|e| {
                NotTaken(format!(
                    "invalid_params: .worktree/ is not ignored in {repo}: {e:#}"
                ))
            })?;
        let parent = Path::new(&root).join(".worktree");
        let tree_path = parent.join(branch);
        if tree_path.exists() {
            return Err(NotTaken(format!("invalid_params: {} exists", tree_path.display())).into());
        }
        std::fs::create_dir_all(&parent).with_context(|| format!("create {}", parent.display()))?;
        let tree = tree_path.to_string_lossy().into_owned();
        crate::git::text(checkout, &["worktree", "add", "-b", branch, &tree, &sha]).await?;
        Ok((crate::scan::real(&tree), sha))
    }

    /// Removes `tree` only while it is what the record says: a worktree of `repo` on `branch`,
    /// with nothing in it that is not committed (`sweep::remove_tree`, #902). `Err` says why it
    /// stays.
    async fn remove_proven(&self, repo: &str, tree: &str, branch: &str) -> Result<()> {
        let path = Path::new(tree);
        // A linked worktree of this very repository, not a checkout that took its path.
        let common = crate::git::text(
            path,
            &["rev-parse", "--path-format=absolute", "--git-common-dir"],
        )
        .await?;
        let ours = Path::new(repo).join(".git");
        if !crate::sweep::is_linked(path)
            || crate::scan::real(common.trim()) != crate::scan::real(&ours.to_string_lossy())
        {
            bail!("worktree_kept: {tree} is no linked worktree of {repo}");
        }
        let on = crate::git::text(path, &["branch", "--show-current"]).await?;
        if on.trim() != branch {
            bail!(
                "worktree_kept: worktree_changed_branch: {tree} is on {:?}, not {branch:?}",
                on.trim()
            );
        }
        let head = crate::git::text(path, &["rev-parse", "HEAD"]).await?;
        crate::sweep::remove_tree(path, head.trim())
            .await
            .map_err(|why| anyhow::anyhow!("worktree_kept: {tree} stays: {why}"))
    }

    /// Takes back a tree `new_tree` just made, and its branch while that is still at `sha`.
    /// `Some`: what stays, and why.
    async fn unmake_tree(&self, repo: &str, tree: &str, branch: &str, sha: &str) -> Option<String> {
        if let Err(e) = self.remove_proven(repo, tree, branch).await {
            return Some(format!("{e:#}"));
        }
        let name = format!("refs/heads/{branch}");
        let dropped = crate::git::text(Path::new(repo), &["update-ref", "-d", &name, sha]).await;
        dropped
            .err()
            .map(|e| format!("branch {branch} stays: {e:#}"))
    }

    async fn wait_terminal(
        &self,
        pane: &str,
        until: &Value,
        ms: u64,
        proof: Option<(u64, Option<String>)>,
    ) -> Result<Value> {
        let until: Vec<&str> = until
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .collect();
        if until.is_empty() {
            return Err(NotTaken("invalid_params: wait.until is empty".into()).into());
        }
        let (snapshot, mut lines, _wr) = self
            .rpc_stream("events.subscribe", json!({ "terminal": pane }))
            .await?;
        let mut term = terminals("events.subscribe", &snapshot)?
            .iter()
            .find(|t| t["address"].as_str() == Some(pane))
            .cloned();
        let mut floor = snapshot["seq"].as_u64().unwrap_or(0);
        let deadline = tokio::time::Instant::now() + Duration::from_millis(ms);
        loop {
            let silent = term.as_ref().is_some_and(|t| read_off_screen(t).is_some());
            if let Some(t) = &term {
                let t = self.seen(t.clone()).await;
                // A finished terminal still sits in Core's snapshots until its `rm` removal;
                // waiting on it would only time out. A kept terminal whose holder was lost is
                // live in Core's vocabulary, but this fleet's pane ended with that program.
                if t["state"].as_str() != Some("live") || lost(&t) {
                    bail!("pane_not_found: {pane} ended while waiting");
                }
                let state = status_word(&t);
                let turn = t["turn"].as_u64().unwrap_or(0);
                let proved = match proof {
                    None => until.contains(&state),
                    Some((after, ref baseline)) => {
                        until.contains(&state)
                            && (turn > after || Some(state.to_string()) != *baseline)
                    }
                };
                if proved {
                    return Ok(json!({ "agent": info(&t) }));
                }
            } else {
                bail!("pane_not_found: {pane} is already gone");
            }
            let now = tokio::time::Instant::now();
            if now >= deadline {
                bail!("timeout: {pane} is not {until:?} after {ms} ms");
            }
            // A screen pushes no event: it is read again, often enough for a short turn (#1760).
            let left = deadline - now;
            let step = if silent { left.min(WAIT_POLL) } else { left };
            let line = match tokio::time::timeout(step, lines.next_line()).await {
                Err(_) if step < left => continue,
                Ok(Ok(Some(line))) => line,
                Ok(Ok(None)) => bail!("core ended the events subscription"),
                Ok(Err(e)) => return Err(e.into()),
                Err(_) => bail!("timeout: {pane} is not {until:?} after {ms} ms"),
            };
            let Ok(ev) = serde_json::from_str::<Value>(&line) else {
                continue;
            };
            match ev["method"].as_str() {
                Some("event") => {
                    let p = &ev["params"];
                    if p["seq"].as_u64().unwrap_or(0) <= floor {
                        continue;
                    }
                    let kind = p["type"].as_str().unwrap_or_default();
                    if matches!(kind, "removed" | "finished" | "lost") {
                        bail!("pane_not_found: {pane} ended while waiting");
                    }
                    if matches!(kind, "created" | "restarted") {
                        term = Some(p["data"].clone());
                    } else if kind == "labels" && p["data"]["record"].is_object() {
                        term = Some(p["data"]["record"].clone());
                    } else if let Some(t) = &mut term {
                        apply_event(t, kind, &p["data"]);
                    }
                }
                Some("missed") => {
                    floor = ev["params"]["seq"].as_u64().unwrap_or(floor);
                    term = terminals("missed", &ev["params"])?
                        .iter()
                        .find(|t| t["address"].as_str() == Some(pane))
                        .cloned();
                }
                _ => {}
            }
        }
    }

    async fn close_terminal(&self, key: &str, workspace: bool) -> Result<Value> {
        // The live one first: a lost terminal may still carry the name of its successor.
        let found = self.kept().await.and_then(|terms| {
            let live: Vec<Value> = terms.iter().filter(|t| !lost(t)).cloned().collect();
            match Self::one(live, key) {
                Err(e) if format!("{e:#}").contains("pane_not_found") => Self::one(terms, key),
                found => found,
            }
        });
        match found {
            Ok(t) => {
                let address = t["address"].as_str().unwrap_or_default();
                match self
                    .rpc("terminal.kill", json!({ "terminal": address }))
                    .await
                {
                    Ok(_) => {}
                    // `rm` can delete the terminal before Core writes kill's answer; the close
                    // then answers not_found although its action exactly succeeded.
                    Err(e)
                        if e.downcast_ref::<NotTaken>()
                            .is_some_and(|n| n.0.contains("pane_not_found")) => {}
                    Err(e) => return Err(e),
                }
                Ok(json!({}))
            }
            Err(e) if workspace && format!("{e:#}").contains("pane_not_found") => {
                Ok(json!({ "closed": true }))
            }
            Err(e) => Err(e),
        }
    }

    /// One herdr method, answered through Core.
    pub async fn call(self: &Arc<Self>, method: &str, p: Value) -> Result<Value> {
        let s = |k: &str| p[k].as_str().unwrap_or_default().to_string();
        match method {
            "ping" => {
                self.rpc("server.status", json!({})).await?;
                Ok(json!({ "protocol": HERDR_PROTOCOL }))
            }
            "agent.list" => {
                let mut agents = Vec::new();
                for t in self.inventory().await? {
                    agents.push(info(&self.seen(t).await));
                }
                Ok(json!({ "agents": agents }))
            }
            "agent.get" => {
                let t = self.terminal(&s("target")).await?;
                Ok(json!({ "agent": info(&self.seen(t).await) }))
            }
            "agent.rename" => {
                let t = self.terminal(&s("target")).await?;
                let pane = t["address"].as_str().unwrap_or_default().to_string();
                let terms = self.inventory().await?;
                self.check_name(&terms, &pane, &s("name"))?;
                self.rpc(
                    "terminal.label",
                    json!({ "terminal": pane, "labels": { "fleet.name": s("name") } }),
                )
                .await?;
                Ok(json!({}))
            }
            "pane.process_info" => {
                let t = self.terminal(&s("pane_id")).await?;
                let pid = t["pid"].as_u64().ok_or_else(|| {
                    NotTaken(format!(
                        "pane_not_found: {} has no live shell pid",
                        s("pane_id")
                    ))
                })?;
                let mut info = json!({ "pane_id": t["address"], "shell_pid": pid });
                // `agent.start` types `exec`, so the agent keeps the shell's pid: past the
                // setup shell, equal numbers would say the shell is alone under a live agent.
                // No group is told there, which reads as "cannot tell".
                if t["labels"]["fleet.shell"] == "setup" {
                    info["foreground_process_group_id"] = t["foreground"]["pid"].clone();
                }
                Ok(json!({ "process_info": info }))
            }
            "workspace.create" => {
                let t = self.launch(&s("cwd"), &[("fleet.shell", "setup")]).await?;
                let pane = address_of(&t)?;
                if self.detach(&pane)
                    && let Err(e) = self.save_trees()
                {
                    // No caller will know this terminal.
                    let _ = self.rpc("terminal.kill", json!({ "terminal": pane })).await;
                    return Err(acted(e));
                }
                Ok(json!({
                    "root_pane": { "pane_id": t["address"] },
                    "workspace": { "workspace_id": t["address"], "worktree": { "checkout_path": s("cwd") } },
                }))
            }
            "worktree.create" => {
                let (repo, branch, base, label) = (s("cwd"), s("branch"), s("base"), s("label"));
                let (tree, sha) = self.new_tree(&repo, &branch, &base).await?;
                let made = match self
                    .launch(
                        &tree,
                        &[("fleet.shell", "setup"), ("fleet.branch", &branch)],
                    )
                    .await
                {
                    Ok(t) => t,
                    Err(e) => {
                        // Core's explicit refusal proves no terminal survived; a lost answer does
                        // not. Only the first may drop the tree the shell may already be using.
                        if e.downcast_ref::<NotTaken>().is_some()
                            && let Some(kept) = self.unmake_tree(&repo, &tree, &branch, &sha).await
                        {
                            return Err(e.context(kept));
                        }
                        return Err(e);
                    }
                };
                let pane = address_of(&made).map_err(acted)?;
                self.detach(&pane);
                {
                    let mut trees = self.trees.lock().unwrap();
                    // None for a tree that is gone, and one a path: an old entry of this path
                    // is replaced.
                    trees.retain(|_, t| Path::new(&t.path).exists());
                    trees.insert(
                        tree.clone(),
                        Tree {
                            pane: Some(pane.clone()),
                            repo: repo.clone(),
                            path: tree.clone(),
                            branch: branch.clone(),
                            label,
                        },
                    );
                }
                if let Err(e) = self.save_trees() {
                    // The shell is already running. The rollback tree may be dropped only when
                    // Core proves it is gone; an uncertain kill leaves both behind, attributed in
                    // memory, rather than a live agent suddenly losing its cwd.
                    let gone = match self.rpc("terminal.kill", json!({ "terminal": pane })).await {
                        Ok(_) => true,
                        Err(kill) => format!("{kill:#}").contains("pane_not_found"),
                    };
                    if gone && let Some(kept) = self.unmake_tree(&repo, &tree, &branch, &sha).await
                    {
                        return Err(acted(e.context(kept)));
                    }
                    return Err(acted(e));
                }
                Ok(json!({
                    "root_pane": { "pane_id": pane },
                    "workspace": { "workspace_id": pane },
                    "worktree": { "path": tree },
                }))
            }
            "worktree.list" => {
                let repo = crate::scan::real(&s("cwd"));
                let worktrees: Vec<Value> = self
                    .trees
                    .lock()
                    .unwrap()
                    .values()
                    .filter(|t| crate::scan::real(&t.repo) == repo && Path::new(&t.path).exists())
                    .map(|t| {
                        json!({
                            "branch": t.branch,
                            "label": t.label,
                            "open_workspace_id": t.pane,
                            "path": t.path,
                        })
                    })
                    .collect();
                Ok(json!({ "worktrees": worktrees }))
            }
            "worktree.remove" => {
                let pane = s("workspace_id");
                let tree = self
                    .trees
                    .lock()
                    .unwrap()
                    .values()
                    .find(|t| t.pane.as_deref() == Some(pane.as_str()))
                    .cloned()
                    .ok_or_else(|| {
                        NotTaken(format!(
                            "invalid_target: {pane} holds no worktree the fleet made here"
                        ))
                    })?;
                // The pane is normally already closed. If it is not, it is part of the workspace
                // being removed, but only while it says it holds this branch: after a restart
                // Core may have handed the address to another terminal. Every unsure answer
                // stops the removal.
                let missing = |e: &anyhow::Error| format!("{e:#}").contains("pane_not_found");
                match self.kept().await.and_then(|terms| Self::one(terms, &pane)) {
                    Ok(t) => {
                        if t["labels"]["fleet.branch"].as_str() != Some(tree.branch.as_str()) {
                            return Err(NotTaken(format!(
                                "worktree_kept: the terminal at {pane} does not hold {}",
                                tree.path
                            ))
                            .into());
                        }
                        match self.rpc("terminal.kill", json!({ "terminal": pane })).await {
                            Ok(_) => {}
                            Err(e) if missing(&e) => {}
                            Err(e) => return Err(e),
                        }
                    }
                    Err(e) if missing(&e) => {}
                    Err(e) => return Err(e),
                }
                // `force` is not passed on: what `--force` would delete is what the proof keeps.
                if Path::new(&tree.path).exists() {
                    self.remove_proven(&tree.repo, &tree.path, &tree.branch)
                        .await
                        .map_err(acted)?;
                }
                self.trees.lock().unwrap().remove(&tree.path);
                self.save_trees().map_err(acted)?;
                Ok(json!({ "removed": tree.path }))
            }
            "pane.close" => self.close_terminal(&s("pane_id"), false).await,
            "workspace.close" => self.close_terminal(&s("workspace_id"), true).await,
            "pane.read" | "agent.read" => {
                let key = if method == "pane.read" {
                    s("pane_id")
                } else {
                    s("target")
                };
                let t = self.terminal(&key).await?;
                let address = t["address"].as_str().unwrap_or_default();
                let read = self
                    .rpc(
                        "terminal.read",
                        json!({ "terminal": address, "lines": p["lines"].as_u64().unwrap_or(0) }),
                    )
                    .await?;
                read_text(&read)?;
                Ok(json!({ "read": read }))
            }
            "pane.wait_for_output" => {
                let t = self.terminal(&s("pane_id")).await?;
                let address = t["address"].as_str().unwrap_or_default().to_string();
                let marker = p["match"]["value"].as_str().unwrap_or_default().to_string();
                let lines = p["lines"].as_u64().unwrap_or(80);
                let ms = p["timeout_ms"].as_u64().unwrap_or(2_000);
                let deadline = tokio::time::Instant::now() + Duration::from_millis(ms);
                loop {
                    let read = self
                        .rpc(
                            "terminal.read",
                            json!({ "terminal": address, "lines": lines }),
                        )
                        .await?;
                    if read_text(&read)?.contains(&marker) {
                        return Ok(json!({}));
                    }
                    if tokio::time::Instant::now() >= deadline {
                        bail!("timeout: {marker:?} not in {address} after {ms} ms");
                    }
                    tokio::time::sleep(WAIT_POLL).await;
                }
            }
            "pane.send_input" => {
                let t = self.terminal(&s("pane_id")).await?;
                if t["labels"]["fleet.shell"].as_str() != Some("setup") {
                    return Err(NotTaken(format!(
                        "agent_pane_busy: {} is not a setup shell",
                        s("pane_id")
                    ))
                    .into());
                }
                let keys: Vec<&str> = p["keys"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str)
                    .collect();
                if keys != ["enter"] {
                    return Err(NotTaken(
                        "invalid_params: pane.send_input is text plus enter".into(),
                    )
                    .into());
                }
                let address = t["address"].as_str().unwrap_or_default();
                self.rpc(
                    "terminal.send",
                    json!({ "terminal": address, "text": s("text") }),
                )
                .await?;
                Ok(json!({}))
            }
            "pane.send_keys" | "agent.send_keys" => {
                let key = if method == "pane.send_keys" {
                    s("pane_id")
                } else {
                    s("target")
                };
                let t = self.terminal(&key).await?;
                let address = t["address"].as_str().unwrap_or_default();
                self.rpc(
                    "terminal.keys",
                    json!({ "terminal": address, "keys": p["keys"] }),
                )
                .await?;
                Ok(json!({}))
            }
            "agent.wait" => {
                let t = self.terminal(&s("target")).await?;
                let pane = t["address"].as_str().unwrap_or_default();
                let ms = p["timeout_ms"].as_u64().unwrap_or(30_000);
                self.wait_terminal(pane, &p["until"], ms, None).await
            }
            "agent.start" => {
                let t = self.terminal(&s("pane_id")).await?;
                let pane = t["address"].as_str().unwrap_or_default().to_string();
                let running = info(&t);
                if t["labels"]["fleet.shell"].as_str() != Some("setup")
                    || !running["agent"].is_null()
                {
                    return Err(
                        NotTaken(format!("agent_pane_busy: {pane} is not a setup shell")).into(),
                    );
                }
                let terms = self.inventory().await?;
                self.check_name(&terms, &pane, &s("name"))?;
                self.rpc(
                    "terminal.label",
                    json!({ "terminal": pane, "labels": {
                        "fleet.name": s("name"), "fleet.kind": s("kind"), "fleet.shell": "",
                    }}),
                )
                .await?;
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
                let line = format!(
                    "exec {}",
                    argv.iter()
                        .map(|a| crate::cmdline::sh_quote(a))
                        .collect::<Vec<_>>()
                        .join(" ")
                );
                let sent = self
                    .rpc("terminal.send", json!({ "terminal": pane, "text": line }))
                    .await;
                if let Err(e) = sent {
                    // Only Core's definite refusal proves nothing was typed. An internal,
                    // cancelled or unavailable answer can be lost after the paste, and restoring
                    // setup then would let a retry type a second exec over the first.
                    if e.downcast_ref::<NotTaken>().is_some() {
                        let _ = self
                            .rpc(
                                "terminal.label",
                                json!({ "terminal": pane, "labels": { "fleet.shell": "setup" } }),
                            )
                            .await;
                    }
                    return Err(e);
                }
                // Typed: every failure from here is unknown-action, never `NotTaken`.
                let ms = p["timeout_ms"].as_u64().unwrap_or(120_000);
                let until = json!(["idle", "working", "done", "blocked", "error"]);
                self.wait_terminal(&pane, &until, ms, Some((0, None)))
                    .await
                    .map_err(acted)
            }
            "agent.prompt" => {
                let t = self.terminal(&s("target")).await?;
                let pane = t["address"].as_str().unwrap_or_default().to_string();
                let mut params = json!({ "terminal": pane, "text": s("text") });
                // What a screen showed before the text was typed: it proves no turn.
                let mut shown = None;
                if let Some(kind) = read_off_screen(&t) {
                    // Core knows nothing of this program: only a prompt known to be empty and
                    // waiting is typed on, read just before.
                    if !crate::program::screen::waits_empty(kind, &self.screen(&pane).await?) {
                        let old = crate::program::screen::reports_from(kind).map_or(
                            String::new(),
                            |from| {
                                format!(
                                    " (a {kind} before {from} reports none, and the faint example \
                                     in its fresh prompt reads as typed text)"
                                )
                            },
                        );
                        return Err(NotTaken(format!(
                            "agent_not_accepting: {} reports no status, and its screen does not show \
                             an empty {kind} prompt that waits{old}; nothing was typed",
                            s("target")
                        ))
                        .into());
                    }
                    shown = Some("idle".to_string());
                } else {
                    let a = info(&t);
                    let state = a["agent_status"].as_str().unwrap_or_default();
                    if a["agent"].is_null() {
                        return Err(NotTaken(format!(
                            "agent_not_accepting: {} reports no status (OSC 7501) and its screen is \
                             not one the fleet reads; nothing was typed",
                            s("target")
                        ))
                        .into());
                    }
                    if !matches!(state, "idle" | "done" | "working") {
                        return Err(NotTaken(format!(
                            "agent_not_accepting: {} is {state}",
                            s("target")
                        ))
                        .into());
                    }
                    // Core's exact-state guard exists for idle and working. `done` cannot be
                    // guarded there, so the turn proof below is what counts for it.
                    if matches!(state, "idle" | "working") {
                        params["if"] = json!(state);
                    }
                }
                let answer = self.rpc("terminal.send", params).await?;
                if p["wait"].is_object() {
                    let wait = &p["wait"];
                    let ms = wait["timeout_ms"].as_u64().unwrap_or(30_000);
                    let baseline = shown.or_else(|| answer["status"].as_str().map(str::to_string));
                    let turn = answer["turn"]
                        .as_u64()
                        .unwrap_or_else(|| t["turn"].as_u64().unwrap_or(0));
                    self.wait_terminal(&pane, &wait["until"], ms, Some((turn, baseline)))
                        .await
                        .map_err(acted)?;
                }
                Ok(json!({}))
            }
            other => Err(NotTaken(format!(
                "unknown_method: {other} has no Herdr App equivalent"
            ))
            .into()),
        }
    }

    /// herdr's `events.subscribe`, directly from Core's push subscription.
    pub async fn subscribe(self: &Arc<Self>, subs: &Value) -> Result<CoreFeed> {
        let labels = json!({ "fleet.instance": self.instance });
        let (snapshot, lines, wr) = self
            .rpc_stream("events.subscribe", json!({ "labels": labels }))
            .await?;
        terminals("events.subscribe", &snapshot)?;
        Ok(CoreFeed::new(
            lines,
            wr,
            self.clone(),
            snapshot,
            wants_of(subs),
        ))
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use serde_json::{Value, json};
    use std::collections::BTreeMap;
    use std::path::{Path, PathBuf};
    use std::sync::{Arc, Mutex};
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    use tokio::net::UnixListener;
    use tokio::sync::broadcast;

    #[derive(Default)]
    struct CoreState {
        terminals: BTreeMap<String, Value>,
        requests: Vec<(String, Value)>,
        next: u32,
        seq: u64,
        events: Option<broadcast::Sender<String>>,
        send_error: Option<String>,
        kill_error: Option<String>,
        drop_run_response: bool,
        /// (method, the whole answer line) instead of the fake's own.
        raw_answer: Option<(String, Value)>,
        /// What `terminal.read` shows.
        screen: Option<String>,
        /// The terminal is a shell that answers: a typed confirmation shows its sum on the
        /// screen, `exec` starts an agent that keeps the shell's pid, a prompt starts a turn.
        shell: bool,
    }

    pub(crate) struct FakeCore {
        socket: PathBuf,
        state: Arc<Mutex<CoreState>>,
        _server: tokio::task::JoinHandle<()>,
    }

    fn labels_of(params: &Value) -> BTreeMap<String, String> {
        params["labels"]
            .as_object()
            .into_iter()
            .flatten()
            .filter_map(|(k, v)| Some((k.clone(), v.as_str()?.to_string())))
            .collect()
    }

    fn matches_labels(t: &Value, labels: &BTreeMap<String, String>) -> bool {
        labels
            .iter()
            .all(|(k, v)| t["labels"][k].as_str() == Some(v))
    }

    fn terminal(address: &str, cwd: &str, labels: Value) -> Value {
        json!({
            "address": address,
            "argv": ["/bin/sh", "-i"],
            "cwd": cwd,
            "state": "live",
            "labels": labels,
            "name": null,
            "status": null,
            "records": {},
            "reported": false,
            "turn": 0,
            "pid": 4321,
            "foreground": { "pid": 4321, "name": "sh", "argv": ["sh"], "cwd": cwd },
        })
    }

    async fn write_json(wr: &mut tokio::net::unix::OwnedWriteHalf, v: Value) {
        wr.write_all(format!("{v}\n").as_bytes()).await.unwrap();
    }

    fn emit(state: &Arc<Mutex<CoreState>>, terminal: &str, kind: &str, data: Value) {
        let line = {
            let mut st = state.lock().unwrap();
            st.seq += 1;
            json!({
                "jsonrpc": "2.0", "method": "event",
                "params": { "type": kind, "terminal": terminal, "data": data, "seq": st.seq }
            })
            .to_string()
        };
        if let Some(tx) = state.lock().unwrap().events.as_ref() {
            let _ = tx.send(line);
        }
    }

    fn set_status(state: &Arc<Mutex<CoreState>>, terminal: &str, word: &str, app: &str) {
        let status = json!({"state": word, "app": app});
        {
            let mut st = state.lock().unwrap();
            let t = st.terminals.get_mut(terminal).unwrap();
            t["status"] = status.clone();
            t["reported"] = json!(true);
        }
        emit(
            state,
            terminal,
            "status",
            json!({"status": status, "records": {}, "reported": true, "status_ms": 1}),
        );
    }

    async fn handle(stream: tokio::net::UnixStream, state: Arc<Mutex<CoreState>>) {
        let (rd, mut wr) = stream.into_split();
        let mut lines = BufReader::new(rd).lines();
        let Some(line) = lines.next_line().await.unwrap() else {
            return;
        };
        let req: Value = serde_json::from_str(&line).unwrap();
        let method = req["method"].as_str().unwrap().to_string();
        let params = req["params"].clone();
        let id = req["id"].clone();
        state
            .lock()
            .unwrap()
            .requests
            .push((method.clone(), params.clone()));
        let raw = state.lock().unwrap().raw_answer.clone();
        if let Some((m, answer)) = raw
            && m == method
        {
            write_json(&mut wr, answer).await;
            return;
        }
        if method == "events.subscribe" {
            let (result, rx) = {
                let mut st = state.lock().unwrap();
                if st.events.is_none() {
                    let (tx, _) = broadcast::channel(64);
                    st.events = Some(tx);
                }
                let rx = st.events.as_ref().unwrap().subscribe();
                let labels = labels_of(&params);
                let terminals: Vec<Value> = st
                    .terminals
                    .values()
                    .filter(|t| matches_labels(t, &labels))
                    .cloned()
                    .collect();
                (
                    json!({"seq": st.seq, "terminals": terminals, "channel": null}),
                    rx,
                )
            };
            write_json(&mut wr, json!({"jsonrpc":"2.0","id":id,"result":result})).await;
            let mut rx = rx;
            while let Ok(line) = rx.recv().await {
                wr.write_all(format!("{line}\n").as_bytes()).await.unwrap();
            }
            return;
        }
        let mut after: Option<(String, String, Value)> = None;
        let mut error: Option<Value> = None;
        let result = {
            let mut st = state.lock().unwrap();
            match method.as_str() {
                "server.status" => json!({"version":"test"}),
                "terminal.list" => {
                    let labels = labels_of(&params);
                    json!({"terminals": st.terminals.values().filter(|t| matches_labels(t, &labels)).cloned().collect::<Vec<_>>()})
                }
                "terminal.run" => {
                    st.next += 1;
                    let address = format!("t{}", st.next);
                    let t = terminal(
                        &address,
                        params["cwd"].as_str().unwrap_or("/"),
                        params["labels"].clone(),
                    );
                    st.terminals.insert(address.clone(), t.clone());
                    after = Some((address, "created".into(), t.clone()));
                    t
                }
                "terminal.label" => {
                    let key = params["terminal"].as_str().unwrap().to_string();
                    let t = st.terminals.get_mut(&key).unwrap();
                    for (k, v) in params["labels"].as_object().unwrap() {
                        if v.as_str().is_none_or(str::is_empty) {
                            t["labels"].as_object_mut().unwrap().remove(k);
                        } else {
                            t["labels"][k] = v.clone();
                        }
                    }
                    let t = t.clone();
                    after = Some((key, "labels".into(), json!({"labels": t["labels"].clone()})));
                    t
                }
                "terminal.send" => {
                    if st.shell {
                        let key = params["terminal"].as_str().unwrap().to_string();
                        let typed = params["text"].as_str().unwrap().to_string();
                        let t = &st.terminals[&key];
                        let setup = t["labels"]["fleet.shell"] == "setup";
                        let answer = json!({"status": t["status"]["state"].clone(), "turn": t["turn"].clone(), "started": false, "wait": null});
                        if setup {
                            st.screen = Some(sums(&typed));
                        } else {
                            let first = typed.starts_with("exec ");
                            if first {
                                st.screen = Some(crate::spawn::tests::READY_BOX.into());
                            }
                            let t = st.terminals.get_mut(&key).unwrap();
                            if first {
                                t["foreground"] = json!({"pid": t["pid"], "name": "claude", "argv": ["claude"], "cwd": t["cwd"]});
                            }
                            let word = if first { "idle" } else { "working" };
                            t["turn"] = json!(u64::from(!first));
                            t["status"] = json!({"state": word, "app": "claude"});
                            t["reported"] = json!(true);
                            after = Some((
                                key,
                                "status".into(),
                                json!({"status": t["status"], "records": {}, "reported": true, "status_ms": 1}),
                            ));
                        }
                        answer
                    } else if let Some(kind) = st.send_error.clone() {
                        error = Some(
                            json!({"code":-32000,"message":format!("send {kind}"),"data":{"kind":kind,"hint":"test"}}),
                        );
                        Value::Null
                    } else {
                        let t = &st.terminals[params["terminal"].as_str().unwrap()];
                        json!({"status": t["status"]["state"].clone(), "turn": t["turn"].clone(), "started": false, "wait": null})
                    }
                }
                "terminal.keys" => json!({"status": null, "turn": 0}),
                "terminal.kill" => {
                    if let Some(kind) = st.kill_error.clone() {
                        error = Some(
                            json!({"code":-32000,"message":format!("kill {kind}"),"data":{"kind":kind}}),
                        );
                        Value::Null
                    } else {
                        let key = params["terminal"].as_str().unwrap();
                        let t = st.terminals.remove(key).unwrap();
                        after = Some((key.into(), "removed".into(), json!({})));
                        t
                    }
                }
                "terminal.read" => {
                    let text = st.screen.clone().unwrap_or_else(|| "screen text".into());
                    json!({"text":text,"complete":true,"how":"screen","why":null})
                }
                other => panic!("unexpected core method {other}"),
            }
        };
        if let Some((key, kind, data)) = after.take() {
            emit(&state, &key, &kind, data);
        }
        if method == "terminal.run" && state.lock().unwrap().drop_run_response {
            return;
        }
        if method == "terminal.kill" && error.is_none() {
            error = Some(
                json!({"code":-32000,"message":"terminal was removed","data":{"kind":"not_found"}}),
            );
        }
        if let Some(error) = error {
            write_json(&mut wr, json!({"jsonrpc":"2.0","id":id,"error":error})).await;
        } else {
            write_json(&mut wr, json!({"jsonrpc":"2.0","id":id,"result":result})).await;
        }
    }

    async fn fake_core(dir: &Path) -> FakeCore {
        let socket = dir.join("core.sock");
        let listener = UnixListener::bind(&socket).unwrap();
        let state = Arc::new(Mutex::new(CoreState::default()));
        let serve_state = state.clone();
        let server = tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                tokio::spawn(handle(stream, serve_state.clone()));
            }
        });
        FakeCore {
            socket,
            state,
            _server: server,
        }
    }

    /// What a shell prints for the `$((a + b))` of a typed confirmation.
    fn sums(typed: &str) -> String {
        let sum = |part: &str| {
            let (left, rest) = part.split_once(" + ")?;
            let right: String = rest.chars().take_while(char::is_ascii_digit).collect();
            Some((left.parse::<u64>().ok()? + right.parse::<u64>().ok()?).to_string())
        };
        let said: Vec<String> = typed.split("$((").skip(1).filter_map(sum).collect();
        said.join("\n")
    }

    /// A Core whose terminals are shells that answer, and the backend of `dir` on it.
    pub(crate) async fn shell_core(dir: &Path) -> (crate::mux::Mux, FakeCore) {
        let core = fake_core(dir).await;
        core.state.lock().unwrap().shell = true;
        (crate::mux::Mux::HerdrApp(backend(&core, dir)), core)
    }

    /// What was typed into terminals, and the keys sent to them, in order.
    pub(crate) fn typed(core: &FakeCore) -> Vec<(String, Value)> {
        let st = core.state.lock().unwrap();
        let typed = st.requests.iter();
        typed
            .filter(|(m, _)| m == "terminal.send" || m == "terminal.keys")
            .cloned()
            .collect()
    }

    fn put_terminal(core: &FakeCore, t: Value) {
        core.state
            .lock()
            .unwrap()
            .terminals
            .insert(t["address"].as_str().unwrap().into(), t);
    }

    fn requests(core: &FakeCore, method: &str) -> Vec<Value> {
        core.state
            .lock()
            .unwrap()
            .requests
            .iter()
            .filter(|(m, _)| m == method)
            .map(|(_, p)| p.clone())
            .collect()
    }

    fn app_stub(dir: &Path) -> PathBuf {
        use std::os::unix::fs::PermissionsExt;
        let bin = dir.join("herdr-app");
        std::fs::write(&bin, "#!/bin/sh\nprintf '%s' '{\"spaces\":[{\"id\":\"space-1\",\"active\":true,\"machine\":null}]}'\n").unwrap();
        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
        bin
    }

    fn backend(core: &FakeCore, dir: &Path) -> Arc<HerdrApp> {
        HerdrApp::for_test(
            &core.socket,
            "inst",
            "sess",
            dir.join("trees.json"),
            app_stub(dir),
        )
    }

    fn fleet_labels(extra: &[(&str, &str)]) -> Value {
        let mut labels = json!({"fleet.instance": "inst"});
        for (k, v) in extra {
            labels[*k] = json!(v);
        }
        labels
    }

    #[test]
    fn core_json_rpc_errors_keep_their_kind_and_uncertain_failures_are_not_refusals() {
        let not_found = json!({
            "code": -32000,
            "message": "t9 does not exist",
            "data": {"kind": "not_found", "hint": "hc ls"}
        });
        let e = refusal("terminal.send", &not_found);
        assert!(e.downcast_ref::<NotTaken>().is_some(), "{e:#}");
        assert!(
            format!("{e:#}").contains("pane_not_found: t9 does not exist"),
            "{e:#}"
        );

        let unavailable = json!({
            "code": -32000,
            "message": "the holder did not answer",
            "data": {"kind": "unavailable", "hint": "retry"}
        });
        let e = refusal("terminal.send", &unavailable);
        assert!(
            e.downcast_ref::<NotTaken>().is_none(),
            "an unavailable send may already have been typed: {e:#}"
        );
        assert!(format!("{e:#}").contains("unavailable"), "{e:#}");

        let settling = json!({
            "code": -32000,
            "message": "t9 is still starting: its output has not settled",
            "data": {"kind": "unavailable", "hint": "nothing was typed; check hc read t9, then retry"}
        });
        let e = refusal("terminal.send", &settling);
        assert!(
            e.downcast_ref::<NotTaken>().is_some(),
            "Core's settle error explicitly proves nothing was typed: {e:#}"
        );
    }

    #[test]
    fn core_terminal_addresses_use_cores_whole_local_alphabet() {
        for pane in ["t1", "t9", "t10", "t1b", "t9z", "t100"] {
            assert!(core_terminal_address(pane), "{pane}");
        }
        for pane in ["", "t", "t0", "t01", "x1", "machine/t1", "t1a", "%1"] {
            assert!(!core_terminal_address(pane), "{pane}");
        }
    }

    #[tokio::test]
    async fn agent_list_scopes_live_local_labeled_terminals() {
        let d = tempfile::tempdir().unwrap();
        let core = fake_core(d.path()).await;
        put_terminal(
            &core,
            terminal(
                "t1",
                "/trees/w-1",
                fleet_labels(&[("fleet.name", "w-1"), ("fleet.kind", "claude")]),
            ),
        );
        core.state.lock().unwrap().terminals.get_mut("t1").unwrap()["status"] =
            json!({"state":"working","app":"claude"});
        put_terminal(
            &core,
            terminal("t2", "/other", json!({"fleet.instance":"other"})),
        );
        let mut finished = terminal("t3", "/done", fleet_labels(&[]));
        finished["state"] = json!("finished");
        put_terminal(&core, finished);
        put_terminal(&core, terminal("machine/t9", "/remote", fleet_labels(&[])));

        let app = backend(&core, d.path());
        let got = app.call("agent.list", json!({})).await.unwrap();
        assert_eq!(
            got,
            json!({"agents": [{
                "pane_id":"t1", "workspace_id":"t1", "cwd":"/trees/w-1",
                "foreground_cwd":"/trees/w-1", "name":"w-1", "agent":"claude", "agent_status":"working"
            }]})
        );
        let one = app
            .call("agent.get", json!({"target":"w-1"}))
            .await
            .unwrap();
        assert_eq!(one["agent"]["pane_id"], "t1");
        let err = app
            .call("agent.get", json!({"target":"t2"}))
            .await
            .unwrap_err();
        assert!(format!("{err:#}").contains("pane_not_found"), "{err:#}");
    }

    #[tokio::test]
    async fn workspace_create_runs_a_labeled_shell_without_core_access_in_its_env() {
        let d = tempfile::tempdir().unwrap();
        let core = fake_core(d.path()).await;
        let app = backend(&core, d.path());
        let got = app
            .call("workspace.create", json!({"cwd":"/tree","label":"w-1"}))
            .await
            .unwrap();
        assert_eq!(got["root_pane"]["pane_id"], "t1");
        assert_eq!(got["workspace"]["workspace_id"], "t1");
        let runs = requests(&core, "terminal.run");
        assert_eq!(runs.len(), 1);
        let run = &runs[0];
        assert_eq!(run["cwd"], "/tree");
        assert_eq!(run["labels"]["fleet.instance"], "inst");
        assert_eq!(run["labels"]["fleet.shell"], "setup");
        assert_eq!(run["labels"]["herdr.space"], "space-1");
        assert_eq!(run["no_parent"], true);
        assert_eq!(run["no_notify"], true);
        assert_eq!(run["rm"], true);
        let script = run["argv"][2].as_str().unwrap();
        assert!(
            script.contains("HERDR_PANE_ID=\"$HC_TERMINAL_ID\""),
            "{script}"
        );
        assert!(script.contains("HERDR_SESSION=sess"), "{script}");
        assert!(
            script.contains(
                "unset HC_SOCKET HC_TERMINAL_SOCKET HC_TERMINAL_ID HC_SESSION HERDR_SOCKET_PATH HERDR_ENV"
            ),
            "{script}"
        );
        assert!(
            run["env"]["HC_SOCKET"].is_null(),
            "the agent env never carries Core's socket"
        );
        assert!(
            run["env"]["HERDR_ENV"].is_null(),
            "with no herdr socket to answer agent.get, this pane is Orca-like to the fleet CLI"
        );
    }

    #[tokio::test]
    async fn agent_rename_refuses_a_name_core_or_a_shell_would_misread() {
        let d = tempfile::tempdir().unwrap();
        let core = fake_core(d.path()).await;
        put_terminal(
            &core,
            terminal("t1", "/tree", fleet_labels(&[("fleet.shell", "setup")])),
        );
        let app = backend(&core, d.path());
        for name in ["-lead", ".hidden", "_private"] {
            let err = app
                .call("agent.rename", json!({"target":"t1","name":name}))
                .await
                .unwrap_err();
            assert!(err.downcast_ref::<NotTaken>().is_some(), "{name}: {err:#}");
        }
    }

    #[tokio::test]
    async fn agent_rename_refuses_a_name_shaped_like_a_future_core_address() {
        let d = tempfile::tempdir().unwrap();
        let core = fake_core(d.path()).await;
        put_terminal(
            &core,
            terminal("t1", "/tree", fleet_labels(&[("fleet.shell", "setup")])),
        );
        let app = backend(&core, d.path());
        let err = app
            .call("agent.rename", json!({"target":"t1","name":"t1b"}))
            .await
            .unwrap_err();
        assert!(err.downcast_ref::<NotTaken>().is_some(), "{err:#}");
        assert!(
            format!("{err:#}").contains("Core terminal address"),
            "{err:#}"
        );
    }

    #[tokio::test]
    async fn agent_start_labels_then_sends_exec_and_waits_for_a_reported_state() {
        let d = tempfile::tempdir().unwrap();
        let core = fake_core(d.path()).await;
        put_terminal(
            &core,
            terminal("t1", "/tree", fleet_labels(&[("fleet.shell", "setup")])),
        );
        let app = backend(&core, d.path());
        let start = {
            let app = app.clone();
            tokio::spawn(async move {
                app.call(
                    "agent.start",
                    json!({"pane_id":"t1","name":"w-1","kind":"claude","args":["--print","two words"],"timeout_ms":2000}),
                )
                .await
            })
        };
        for _ in 0..100 {
            if !requests(&core, "terminal.send").is_empty() {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
        assert_eq!(requests(&core, "terminal.send").len(), 1);
        set_status(&core.state, "t1", "working", "claude");
        start.await.unwrap().unwrap();
        let labels = requests(&core, "terminal.label");
        assert_eq!(labels.len(), 1);
        assert_eq!(labels[0]["labels"]["fleet.name"], "w-1");
        assert_eq!(labels[0]["labels"]["fleet.kind"], "claude");
        assert_eq!(labels[0]["labels"]["fleet.shell"], "");
        let send = &requests(&core, "terminal.send")[0];
        assert_eq!(send["terminal"], "t1");
        assert_eq!(send["text"], "exec claude --print 'two words'");
    }

    #[tokio::test]
    async fn agent_start_restores_setup_only_when_core_proves_nothing_was_typed() {
        let d = tempfile::tempdir().unwrap();
        let core = fake_core(d.path()).await;
        put_terminal(
            &core,
            terminal("t1", "/tree", fleet_labels(&[("fleet.shell", "setup")])),
        );
        let app = backend(&core, d.path());

        core.state.lock().unwrap().send_error = Some("status_mismatch".into());
        let err = app
            .call(
                "agent.start",
                json!({"pane_id":"t1","name":"w-1","kind":"claude","args":[]}),
            )
            .await
            .unwrap_err();
        assert!(err.downcast_ref::<NotTaken>().is_some(), "{err:#}");
        assert_eq!(
            core.state.lock().unwrap().terminals["t1"]["labels"]["fleet.shell"],
            "setup",
            "Core says nothing was typed, so the pane is still a setup shell"
        );

        core.state.lock().unwrap().send_error = Some("unavailable".into());
        let err = app
            .call(
                "agent.start",
                json!({"pane_id":"t1","name":"w-1","kind":"claude","args":[]}),
            )
            .await
            .unwrap_err();
        assert!(err.downcast_ref::<NotTaken>().is_none(), "{err:#}");
        assert!(
            core.state.lock().unwrap().terminals["t1"]["labels"]
                .get("fleet.shell")
                .is_none(),
            "an unavailable answer proves nothing: the exec may already be typed"
        );
    }

    #[tokio::test]
    async fn agent_prompt_proves_a_new_turn_before_done_counts_again() {
        let d = tempfile::tempdir().unwrap();
        let core = fake_core(d.path()).await;
        let mut t = terminal(
            "t1",
            "/tree",
            fleet_labels(&[("fleet.name", "w-1"), ("fleet.kind", "claude")]),
        );
        t["status"] = json!({"state":"done","app":"claude"});
        t["reported"] = json!(true);
        t["turn"] = json!(7);
        put_terminal(&core, t);
        let app = backend(&core, d.path());

        let err = app
            .call(
                "agent.prompt",
                json!({"target":"w-1","text":"brief","wait":{"until":["working","blocked","done"],"timeout_ms":40}}),
            )
            .await
            .unwrap_err();
        assert!(format!("{err:#}").contains("timeout"), "{err:#}");

        let prompt = {
            let app = app.clone();
            tokio::spawn(async move {
                app.call(
                    "agent.prompt",
                    json!({"target":"w-1","text":"brief","wait":{"until":["working","blocked","done"],"timeout_ms":2000}}),
                )
                .await
            })
        };
        for _ in 0..100 {
            if requests(&core, "terminal.send").len() == 2 {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
        assert_eq!(requests(&core, "terminal.send").len(), 2);
        {
            let mut st = core.state.lock().unwrap();
            st.terminals.get_mut("t1").unwrap()["turn"] = json!(8);
        }
        emit(&core.state, "t1", "turn", json!({"turn": 8}));
        prompt.await.unwrap().unwrap();
    }

    #[tokio::test]
    async fn agent_prompts_turn_proof_still_requires_a_waited_for_state() {
        let d = tempfile::tempdir().unwrap();
        let core = fake_core(d.path()).await;
        let mut t = terminal(
            "t1",
            "/tree",
            fleet_labels(&[("fleet.name", "w-1"), ("fleet.kind", "claude")]),
        );
        t["status"] = json!({"state":"done","app":"claude"});
        t["reported"] = json!(true);
        t["turn"] = json!(7);
        put_terminal(&core, t);
        let app = backend(&core, d.path());

        let prompt = {
            let app = app.clone();
            tokio::spawn(async move {
                app.call(
                    "agent.prompt",
                    json!({"target":"w-1","text":"brief","wait":{"until":["done"],"timeout_ms":120}}),
                )
                .await
            })
        };
        for _ in 0..100 {
            if !requests(&core, "terminal.send").is_empty() {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
        assert_eq!(requests(&core, "terminal.send").len(), 1);
        {
            let mut st = core.state.lock().unwrap();
            let t = st.terminals.get_mut("t1").unwrap();
            t["turn"] = json!(8);
            t["status"] = json!({"state":"error","app":"claude"});
        }
        set_status(&core.state, "t1", "error", "claude");
        emit(&core.state, "t1", "turn", json!({"turn": 8}));
        let err = prompt.await.unwrap().unwrap_err();
        assert!(
            format!("{err:#}").contains("timeout"),
            "a turn that ended in error is not the waited-for done: {err:#}"
        );
    }

    #[tokio::test]
    async fn core_events_become_herdr_events_and_close_ends_a_pane_watch() {
        let d = tempfile::tempdir().unwrap();
        let core = fake_core(d.path()).await;
        put_terminal(
            &core,
            terminal("t1", "/tree", fleet_labels(&[("fleet.shell", "setup")])),
        );
        let app = backend(&core, d.path());
        let mut sub = app
            .subscribe(&json!([
                {"type":"pane.agent_detected"},
                {"type":"pane.closed"},
                {"type":"pane.agent_status_changed","pane_id":"t1"}
            ]))
            .await
            .unwrap();
        let labels = fleet_labels(&[
            ("fleet.shell", ""),
            ("fleet.name", "w-1"),
            ("fleet.kind", "claude"),
        ]);
        {
            let mut st = core.state.lock().unwrap();
            st.terminals.get_mut("t1").unwrap()["labels"] = labels.clone();
        }
        emit(&core.state, "t1", "labels", json!({"labels": labels}));
        set_status(&core.state, "t1", "idle", "claude");
        let first: Value = serde_json::from_str(&sub.next().await.unwrap()).unwrap();
        assert_eq!(first["event"], "pane_agent_detected");
        assert_eq!(first["data"]["pane_id"], "t1");
        let initial: Value = serde_json::from_str(&sub.next().await.unwrap()).unwrap();
        assert_eq!(initial["event"], "pane.agent_status_changed");
        assert_eq!(initial["data"]["agent_status"], "idle");
        set_status(&core.state, "t1", "working", "claude");
        let working: Value = serde_json::from_str(&sub.next().await.unwrap()).unwrap();
        assert_eq!(working["event"], "pane.agent_status_changed");
        assert_eq!(working["data"]["agent"], "claude");
        assert_eq!(working["data"]["agent_status"], "working");
        let key = {
            let mut st = core.state.lock().unwrap();
            st.terminals.remove("t1");
            "t1"
        };
        emit(&core.state, key, "removed", json!({}));
        let mut saw_closed = false;
        for _ in 0..3 {
            let Some(line) = sub.next().await else { break };
            let ev: Value = serde_json::from_str(&line).unwrap();
            saw_closed |= ev["event"] == "pane_closed";
        }
        assert!(saw_closed);
    }

    #[tokio::test]
    async fn a_status_watch_for_a_pane_already_gone_ends_at_once() {
        let d = tempfile::tempdir().unwrap();
        let core = fake_core(d.path()).await;
        let app = backend(&core, d.path());
        let mut sub = app
            .subscribe(&json!([{ "type": "pane.agent_status_changed", "pane_id": "t9" }]))
            .await
            .unwrap();
        let answered =
            tokio::time::timeout(std::time::Duration::from_millis(100), sub.next()).await;
        assert!(
            matches!(answered, Ok(None)),
            "a watch that starts after its pane is gone must end, not wait forever: {answered:?}"
        );
    }

    #[tokio::test]
    async fn pane_close_accepts_a_kill_answer_lost_to_the_terminals_rm_race() {
        let d = tempfile::tempdir().unwrap();
        let core = fake_core(d.path()).await;
        put_terminal(
            &core,
            terminal("t1", "/tree", fleet_labels(&[("fleet.shell", "setup")])),
        );
        let app = backend(&core, d.path());
        app.call("pane.close", json!({"pane_id":"t1"}))
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn worktree_remove_does_not_drop_a_tree_while_its_terminal_may_still_be_alive() {
        let d = tempfile::tempdir().unwrap();
        let core = fake_core(d.path()).await;
        put_terminal(
            &core,
            terminal(
                "t1",
                "/tree",
                fleet_labels(&[("fleet.shell", "setup"), ("fleet.branch", "w-1")]),
            ),
        );
        let app = backend(&core, d.path());
        app.trees.lock().unwrap().insert(
            "/tree".into(),
            Tree {
                pane: Some("t1".into()),
                repo: "/repo".into(),
                path: "/tree".into(),
                branch: "w-1".into(),
                label: "w-1".into(),
            },
        );
        core.state.lock().unwrap().kill_error = Some("unavailable".into());
        let err = app
            .call("worktree.remove", json!({"workspace_id":"t1","force":true}))
            .await
            .unwrap_err();
        assert!(
            format!("{err:#}").contains("unavailable"),
            "the failed kill must stop the removal before git runs: {err:#}"
        );
        assert!(
            app.trees.lock().unwrap().contains_key("/tree"),
            "the worktree stays attributed while its terminal may still be alive"
        );
    }

    #[tokio::test]
    async fn worktree_create_does_not_unmake_the_tree_when_cleanup_kill_is_uncertain() {
        let d = tempfile::tempdir().unwrap();
        let repo = d.path().join("repo");
        std::fs::create_dir(&repo).unwrap();
        let git = |args: &[&str]| {
            let out = std::process::Command::new("git")
                .arg("-C")
                .arg(&repo)
                .args(args)
                .env("GIT_CONFIG_GLOBAL", "/dev/null")
                .env("GIT_AUTHOR_NAME", "t")
                .env("GIT_AUTHOR_EMAIL", "t@t")
                .env("GIT_COMMITTER_NAME", "t")
                .env("GIT_COMMITTER_EMAIL", "t@t")
                .output()
                .unwrap();
            assert!(
                out.status.success(),
                "git {args:?}: {}",
                String::from_utf8_lossy(&out.stderr)
            );
        };
        git(&["init"]);
        std::fs::write(repo.join(".gitignore"), ".worktree/\n").unwrap();
        git(&["add", ".gitignore"]);
        git(&["commit", "-m", "init"]);

        let core = fake_core(d.path()).await;
        core.state.lock().unwrap().kill_error = Some("unavailable".into());
        std::fs::create_dir(d.path().join("trees.tmp")).unwrap();
        let app = backend(&core, d.path());
        let err = app
            .call(
                "worktree.create",
                json!({"cwd":repo,"branch":"w-1","base":"HEAD","label":"w-1"}),
            )
            .await
            .unwrap_err();
        assert!(
            err.downcast_ref::<NotTaken>().is_none(),
            "the terminal did start, so the failed save is an acted error: {err:#}"
        );
        assert!(
            repo.join(".worktree/w-1").exists(),
            "the tree must stay while the terminal that may be using it is unaccounted for"
        );
        assert!(
            core.state.lock().unwrap().terminals.contains_key("t1"),
            "the uncertain kill did not remove the terminal"
        );
    }

    #[tokio::test]
    async fn worktree_create_does_not_unmake_the_tree_when_the_launch_answer_is_lost() {
        let d = tempfile::tempdir().unwrap();
        let repo = d.path().join("repo");
        std::fs::create_dir(&repo).unwrap();
        let git = |args: &[&str]| {
            let out = std::process::Command::new("git")
                .arg("-C")
                .arg(&repo)
                .args(args)
                .env("GIT_CONFIG_GLOBAL", "/dev/null")
                .env("GIT_AUTHOR_NAME", "t")
                .env("GIT_AUTHOR_EMAIL", "t@t")
                .env("GIT_COMMITTER_NAME", "t")
                .env("GIT_COMMITTER_EMAIL", "t@t")
                .output()
                .unwrap();
            assert!(
                out.status.success(),
                "git {args:?}: {}",
                String::from_utf8_lossy(&out.stderr)
            );
        };
        git(&["init"]);
        std::fs::write(repo.join(".gitignore"), ".worktree/\n").unwrap();
        git(&["add", ".gitignore"]);
        git(&["commit", "-m", "init"]);

        let core = fake_core(d.path()).await;
        core.state.lock().unwrap().drop_run_response = true;
        let app = backend(&core, d.path());
        let err = app
            .call(
                "worktree.create",
                json!({"cwd":repo,"branch":"w-1","base":"HEAD","label":"w-1"}),
            )
            .await
            .unwrap_err();
        assert!(
            err.downcast_ref::<NotTaken>().is_none(),
            "a lost terminal.run answer is uncertain, never a clean refusal: {err:#}"
        );
        assert!(
            repo.join(".worktree/w-1").exists(),
            "the tree must stay while the terminal that may be using it is unaccounted for"
        );
        assert!(
            core.state.lock().unwrap().terminals.contains_key("t1"),
            "the fake really did launch a terminal before losing the answer"
        );
    }

    #[tokio::test]
    async fn the_worktree_map_survives_a_backend_restart() {
        let d = tempfile::tempdir().unwrap();
        let repo = d.path().join("repo");
        std::fs::create_dir(&repo).unwrap();
        let git = |args: &[&str]| {
            let out = std::process::Command::new("git")
                .arg("-C")
                .arg(&repo)
                .args(args)
                .env("GIT_CONFIG_GLOBAL", "/dev/null")
                .env("GIT_AUTHOR_NAME", "t")
                .env("GIT_AUTHOR_EMAIL", "t@t")
                .env("GIT_COMMITTER_NAME", "t")
                .env("GIT_COMMITTER_EMAIL", "t@t")
                .output()
                .unwrap();
            assert!(
                out.status.success(),
                "git {args:?}: {}",
                String::from_utf8_lossy(&out.stderr)
            );
        };
        git(&["init"]);
        std::fs::write(repo.join(".gitignore"), ".worktree/\n").unwrap();
        git(&["add", ".gitignore"]);
        git(&["commit", "-m", "init"]);

        let core = fake_core(d.path()).await;
        let state_file = d.path().join("trees.json");
        let app = HerdrApp::for_test(
            &core.socket,
            "inst",
            "sess",
            state_file.clone(),
            app_stub(d.path()),
        );
        let made = app
            .call(
                "worktree.create",
                json!({"cwd":repo,"branch":"w-1","base":"HEAD","label":"w-1 #1"}),
            )
            .await
            .unwrap();
        let tree = repo.join(".worktree/w-1");
        assert!(tree.join(".git").is_file());
        // git's own path, which on a Mac has `/private` before the temp dir.
        let real = tree.canonicalize().unwrap();
        assert_eq!(made["worktree"]["path"], json!(real.to_string_lossy()));
        drop(app);

        let restarted =
            HerdrApp::for_test(&core.socket, "inst", "sess", state_file, app_stub(d.path()));
        let list = restarted
            .call("worktree.list", json!({"cwd":repo}))
            .await
            .unwrap();
        assert_eq!(list["worktrees"].as_array().unwrap().len(), 1);
        assert_eq!(list["worktrees"][0]["branch"], "w-1");
        assert_eq!(list["worktrees"][0]["label"], "w-1 #1");
        assert_eq!(list["worktrees"][0]["open_workspace_id"], "t1");
        restarted
            .call("worktree.remove", json!({"workspace_id":"t1","force":true}))
            .await
            .unwrap();
        assert!(!tree.exists());
        let empty = restarted
            .call("worktree.list", json!({"cwd":repo}))
            .await
            .unwrap();
        assert_eq!(empty["worktrees"], json!([]));
    }

    #[tokio::test]
    async fn a_wait_on_a_terminal_already_ended_fails_as_gone_not_timeout() {
        let d = tempfile::tempdir().unwrap();
        let core = fake_core(d.path()).await;
        let mut t = terminal("t1", "/repo", fleet_labels(&[]));
        t["state"] = json!("finished");
        t["status"] = Value::Null;
        put_terminal(&core, t);
        let app = backend(&core, d.path());
        let started = tokio::time::Instant::now();
        let err = app
            .wait_terminal("t1", &json!(["idle"]), 5_000, None)
            .await
            .unwrap_err();
        assert!(format!("{err:#}").contains("pane_not_found"), "{err:#}");
        assert!(started.elapsed() < Duration::from_secs(1), "{err:#}");
    }

    /// Against a real Herdr App and herdr-core:
    /// `AGENT_FLEET_TEST_CORE_SOCKET=/path/to/core.sock cargo test herdr_app_live -- --ignored`.
    /// Makes a throwaway repo, one labeled terminal in the window's active local space, a
    /// worktree and a status-reporting throwaway program, then closes and removes both.
    #[tokio::test]
    #[ignore]
    async fn herdr_app_live() {
        let socket = std::env::var_os("AGENT_FLEET_TEST_CORE_SOCKET")
            .map(PathBuf::from)
            .expect("set AGENT_FLEET_TEST_CORE_SOCKET to the machine's herdr-core socket");
        let d = tempfile::tempdir().unwrap();
        let repo = d.path().join("repo");
        std::fs::create_dir(&repo).unwrap();
        let git = |args: &[&str]| {
            let out = std::process::Command::new("git")
                .arg("-C")
                .arg(&repo)
                .args(args)
                .env("GIT_CONFIG_GLOBAL", "/dev/null")
                .env("GIT_AUTHOR_NAME", "t")
                .env("GIT_AUTHOR_EMAIL", "t@t")
                .env("GIT_COMMITTER_NAME", "t")
                .env("GIT_COMMITTER_EMAIL", "t@t")
                .output()
                .unwrap();
            assert!(
                out.status.success(),
                "git {args:?}: {}",
                String::from_utf8_lossy(&out.stderr)
            );
        };
        git(&["init"]);
        std::fs::write(repo.join(".gitignore"), ".worktree/\n").unwrap();
        git(&["add", ".gitignore"]);
        git(&["commit", "-m", "init"]);

        let program = d.path().join("fake-agent");
        std::fs::write(
            &program,
            "#!/bin/sh\nprintf '\\033]7501;state=idle:app=fakeagent\\033\\\\'\nwhile :; do sleep 60; done\n",
        )
        .unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
        }

        let instance = format!("live-{}", std::process::id());
        let app = Arc::new(
            HerdrApp::new(socket, &instance, "live", d.path().join("trees.json")).unwrap(),
        );
        app.call("ping", json!({})).await.unwrap();
        let branch = format!("fleet-live-{}", std::process::id());
        let made = app
            .call(
                "worktree.create",
                json!({"cwd":repo,"branch":branch,"base":"HEAD","label":"live"}),
            )
            .await
            .unwrap();
        let pane = made["root_pane"]["pane_id"].as_str().unwrap().to_string();
        let tree = made["worktree"]["path"].as_str().unwrap().to_string();
        app.call(
            "pane.send_input",
            json!({"pane_id":pane,"text":"printf '%s\\n' $((40 + 2))","keys":["enter"]}),
        )
        .await
        .unwrap();
        app.call(
            "pane.wait_for_output",
            json!({"pane_id":pane,"match":{"type":"substring","value":"42"},"timeout_ms":10_000}),
        )
        .await
        .unwrap();
        let started = app
            .call(
                "agent.start",
                json!({"pane_id":pane,"name":"live-agent","kind":program,"args":[],"timeout_ms":10_000}),
            )
            .await
            .unwrap();
        assert_eq!(started["agent"]["agent_status"], "idle");
        let got = app
            .call("agent.get", json!({"target":"live-agent"}))
            .await
            .unwrap();
        assert_eq!(got["agent"]["agent"], "fakeagent");
        assert_eq!(got["agent"]["cwd"], tree.as_str());

        let mut closed = app
            .subscribe(&json!([{ "type": "pane.closed" }]))
            .await
            .unwrap();
        app.call("worktree.remove", json!({"workspace_id":pane,"force":true}))
            .await
            .unwrap();
        let ev = tokio::time::timeout(Duration::from_secs(10), closed.next())
            .await
            .unwrap()
            .unwrap();
        assert!(ev.contains(&pane), "{ev}");
        assert!(!Path::new(&tree).exists());
    }

    /// A main checkout that ignores `.worktree/`, with one commit.
    fn repo(dir: &Path) -> PathBuf {
        let repo = dir.join("repo");
        std::fs::create_dir(&repo).unwrap();
        git(&repo, &["init"]);
        std::fs::write(repo.join(".gitignore"), ".worktree/\n").unwrap();
        git(&repo, &["add", ".gitignore"]);
        git(&repo, &["commit", "-m", "init"]);
        repo
    }

    fn git(at: &Path, args: &[&str]) {
        let out = std::process::Command::new("git")
            .arg("-C")
            .arg(at)
            .args(args)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_AUTHOR_NAME", "t")
            .env("GIT_AUTHOR_EMAIL", "t@t")
            .env("GIT_COMMITTER_NAME", "t")
            .env("GIT_COMMITTER_EMAIL", "t@t")
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }

    async fn make_tree(app: &Arc<HerdrApp>, repo: &Path) -> (String, PathBuf) {
        let made = app
            .call(
                "worktree.create",
                json!({"cwd":repo,"branch":"w-1","base":"HEAD","label":"w-1"}),
            )
            .await
            .unwrap();
        (
            made["workspace"]["workspace_id"].as_str().unwrap().into(),
            made["worktree"]["path"].as_str().unwrap().into(),
        )
    }

    async fn remove(app: &Arc<HerdrApp>, pane: &str) -> Result<Value> {
        app.call("worktree.remove", json!({"workspace_id":pane,"force":true}))
            .await
    }

    #[tokio::test]
    async fn a_forced_remove_keeps_uncommitted_work() {
        let d = tempfile::tempdir().unwrap();
        let repo = repo(d.path());
        let core = fake_core(d.path()).await;
        let app = backend(&core, d.path());
        let (pane, tree) = make_tree(&app, &repo).await;
        std::fs::write(tree.join("work"), "not committed").unwrap();
        let err = remove(&app, &pane).await.unwrap_err();
        assert!(format!("{err:#}").contains("worktree_kept"), "{err:#}");
        assert!(tree.join("work").exists());
        let held = app.trees.lock().unwrap();
        assert!(
            held.values()
                .any(|t| t.pane.as_deref() == Some(pane.as_str()))
        );
    }

    #[tokio::test]
    async fn a_tree_on_another_branch_stays() {
        let d = tempfile::tempdir().unwrap();
        let repo = repo(d.path());
        let core = fake_core(d.path()).await;
        let app = backend(&core, d.path());
        let (pane, tree) = make_tree(&app, &repo).await;
        git(&tree, &["checkout", "-b", "other"]);
        let err = remove(&app, &pane).await.unwrap_err();
        assert!(
            format!("{err:#}").contains("worktree_changed_branch"),
            "{err:#}"
        );
        assert!(tree.exists());
    }

    #[tokio::test]
    async fn an_old_record_never_takes_a_later_terminal_or_tree() {
        let d = tempfile::tempdir().unwrap();
        let repo = repo(d.path());
        let core = fake_core(d.path()).await;
        let app = backend(&core, d.path());
        let (pane, tree) = make_tree(&app, &repo).await;
        // Core restarted and gave the address to another terminal.
        put_terminal(
            &core,
            terminal(
                &pane,
                "/elsewhere",
                fleet_labels(&[("fleet.branch", "w-2")]),
            ),
        );
        let err = remove(&app, &pane).await.unwrap_err();
        assert!(err.downcast_ref::<NotTaken>().is_some(), "{err:#}");
        assert!(requests(&core, "terminal.kill").is_empty());
        assert!(tree.exists());

        // The same branch made again: the old record for that path goes.
        git(&repo, &["worktree", "remove", &tree.to_string_lossy()]);
        git(&repo, &["branch", "-d", "w-1"]);
        core.state.lock().unwrap().terminals.clear();
        let (again, _) = make_tree(&app, &repo).await;
        let held: Vec<Option<String>> = app
            .trees
            .lock()
            .unwrap()
            .values()
            .map(|t| t.pane.clone())
            .collect();
        assert_eq!(held, [Some(again)]);
    }

    #[tokio::test]
    async fn a_record_of_a_tree_already_gone_is_dropped() {
        let d = tempfile::tempdir().unwrap();
        let repo = repo(d.path());
        let core = fake_core(d.path()).await;
        let app = backend(&core, d.path());
        let (pane, tree) = make_tree(&app, &repo).await;
        git(&repo, &["worktree", "remove", &tree.to_string_lossy()]);
        remove(&app, &pane).await.unwrap();
        assert!(app.trees.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn an_unreadable_app_answer_leaves_no_tree_behind() {
        let d = tempfile::tempdir().unwrap();
        let repo = repo(d.path());
        let core = fake_core(d.path()).await;
        let bin = d.path().join("app");
        crate::write_script(&bin, "#!/bin/sh\necho not json\n");
        let app = HerdrApp::for_test(&core.socket, "inst", "sess", d.path().join("t.json"), bin);
        let err = app
            .call(
                "worktree.create",
                json!({"cwd":repo,"branch":"w-1","base":"HEAD","label":"w-1"}),
            )
            .await
            .unwrap_err();
        assert!(err.downcast_ref::<NotTaken>().is_some(), "{err:#}");
        assert!(!repo.join(".worktree/w-1").exists(), "{err:#}");
        // The branch went with it, so the same spawn can be tried again.
        git(&repo, &["branch", "w-1"]);
    }

    #[tokio::test]
    async fn a_lost_terminal_is_not_listed_and_is_still_closed() {
        let d = tempfile::tempdir().unwrap();
        let core = fake_core(d.path()).await;
        let mut t = terminal("t1", "/tree", fleet_labels(&[("fleet.name", "w-1")]));
        t["pid"] = Value::Null;
        t["reason"] = json!("holder_gone");
        put_terminal(&core, t);
        let app = backend(&core, d.path());
        let list = app.call("agent.list", json!({})).await.unwrap();
        assert_eq!(list["agents"], json!([]));
        assert!(!app.lists("t1").await.unwrap());
        app.call("pane.close", json!({"pane_id":"t1"}))
            .await
            .unwrap();
        assert_eq!(requests(&core, "terminal.kill").len(), 1);
    }

    #[tokio::test]
    async fn an_answer_that_cannot_be_read_is_neither_empty_nor_done() {
        let d = tempfile::tempdir().unwrap();
        let core = fake_core(d.path()).await;
        let app = backend(&core, d.path());
        for answer in [
            json!({"jsonrpc":"2.0","id":"fleet"}),
            json!({"jsonrpc":"2.0","id":"fleet","result":{}}),
        ] {
            core.state.lock().unwrap().raw_answer = Some(("terminal.list".into(), answer));
            for (method, params) in [
                ("agent.list", json!({})),
                ("pane.close", json!({"pane_id":"t1"})),
                ("workspace.close", json!({"workspace_id":"t1"})),
            ] {
                let err = app.call(method, params).await.unwrap_err();
                assert!(format!("{err:#}").contains("unreadable"), "{err:#}");
                assert!(err.downcast_ref::<NotTaken>().is_none(), "{err:#}");
            }
        }
    }

    #[test]
    fn only_a_named_refusal_says_nothing_was_done() {
        for (err, refused) in [
            (json!({"data":{"kind":"denied"}}), true),
            (json!({"code":-32601,"message":"no such method"}), true),
            (json!({"data":{"kind":"something_new"}}), false),
            (json!({"code":-32603,"message":"internal"}), false),
        ] {
            let e = refusal("terminal.send", &err);
            assert_eq!(e.downcast_ref::<NotTaken>().is_some(), refused, "{err}");
        }
    }

    #[tokio::test]
    async fn an_entry_without_state_or_labels_is_no_proof_of_a_gone_pane() {
        for missing in ["state", "labels"] {
            let mut t = terminal("t1", "/tree", fleet_labels(&[]));
            t.as_object_mut().unwrap().remove(missing);
            let list = json!({ "terminals": [t] });
            let why = terminals("terminal.list", &list).unwrap_err().to_string();
            assert!(why.contains("without a state or labels"), "{why}");
        }
    }

    #[test]
    fn a_labels_event_without_labels_keeps_them() {
        let mut t = terminal("t1", "/tree", fleet_labels(&[("fleet.name", "w-1")]));
        apply_event(&mut t, "labels", &json!({}));
        assert_eq!(t["labels"]["fleet.name"], "w-1");
    }

    #[tokio::test]
    async fn a_silent_screen_is_read_once_for_all_who_look() {
        let d = tempfile::tempdir().unwrap();
        let core = fake_core(d.path()).await;
        let mut t = terminal("t1", "/tree", fleet_labels(&[("fleet.kind", "claude")]));
        t["reported"] = json!(false);
        put_terminal(&core, t.clone());
        let app = backend(&core, d.path());
        assert!(read_off_screen(&t).is_some(), "a silent agent");
        let age = Duration::from_secs(600);
        let looks = (0..5).map(|_| app.seen_within(t.clone(), age));
        futures_util::future::join_all(looks).await;
        assert_eq!(requests(&core, "terminal.read").len(), 1);
    }

    #[tokio::test]
    async fn an_event_from_before_a_resync_proves_nothing() {
        let d = tempfile::tempdir().unwrap();
        let core = fake_core(d.path()).await;
        let t = terminal("t1", "/tree", fleet_labels(&[("fleet.name", "w-1")]));
        put_terminal(&core, t.clone());
        let app = backend(&core, d.path());
        let waiting = {
            let app = app.clone();
            tokio::spawn(async move {
                app.call(
                    "agent.wait",
                    json!({"target":"w-1","until":["idle"],"timeout_ms":300}),
                )
                .await
            })
        };
        let events = loop {
            let tx = core.state.lock().unwrap().events.clone();
            if let Some(tx) = tx.filter(|t| t.receiver_count() > 0) {
                break tx;
            }
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        };
        events
            .send(json!({"method":"missed","params":{"seq":100,"terminals":[t]}}).to_string())
            .unwrap();
        events
            .send(
                json!({"method":"event","params":{"seq":50,"type":"status","terminal":"t1",
                    "data":{"status":{"state":"idle","app":"claude"}}}})
                .to_string(),
            )
            .unwrap();
        let err = waiting.await.unwrap().unwrap_err();
        assert!(format!("{err:#}").contains("timeout"), "{err:#}");
    }

    #[tokio::test]
    async fn agent_start_takes_only_a_setup_shell_with_no_agent() {
        let d = tempfile::tempdir().unwrap();
        let core = fake_core(d.path()).await;
        put_terminal(&core, terminal("t1", "/tree", fleet_labels(&[])));
        let mut busy = terminal("t2", "/tree", fleet_labels(&[("fleet.shell", "setup")]));
        busy["status"] = json!({"state":"idle","app":"claude"});
        put_terminal(&core, busy);
        let app = backend(&core, d.path());
        for pane in ["t1", "t2"] {
            let err = app
                .call(
                    "agent.start",
                    json!({"pane_id":pane,"name":"w-1","kind":"claude","args":[]}),
                )
                .await
                .unwrap_err();
            assert!(format!("{err:#}").contains("agent_pane_busy"), "{err:#}");
        }
        assert!(requests(&core, "terminal.send").is_empty());
        assert!(requests(&core, "terminal.label").is_empty());
    }

    #[tokio::test]
    async fn agent_prompt_types_nothing_into_an_agent_not_waiting_for_it() {
        let d = tempfile::tempdir().unwrap();
        let core = fake_core(d.path()).await;
        let app = backend(&core, d.path());
        for status in [
            Value::Null,
            json!({"state":"blocked","app":"claude"}),
            json!({"state":"error","app":"claude"}),
        ] {
            let mut t = terminal("t1", "/tree", fleet_labels(&[("fleet.name", "w-1")]));
            t["status"] = status;
            put_terminal(&core, t);
            let err = app
                .call("agent.prompt", json!({"target":"w-1","text":"brief"}))
                .await
                .unwrap_err();
            assert!(err.downcast_ref::<NotTaken>().is_some(), "{err:#}");
        }
        assert!(requests(&core, "terminal.send").is_empty());
    }

    #[tokio::test]
    async fn a_reissued_address_does_not_lose_the_older_trees_record() {
        let d = tempfile::tempdir().unwrap();
        let repo = repo(d.path());
        let core = fake_core(d.path()).await;
        let app = backend(&core, d.path());
        let (pane, old) = make_tree(&app, &repo).await;
        // Core restarted: its terminals are gone and it counts from t1 again.
        {
            let mut st = core.state.lock().unwrap();
            st.terminals.clear();
            st.next = 0;
        }
        let made = app
            .call(
                "worktree.create",
                json!({"cwd":repo,"branch":"w-2","base":"HEAD","label":"w-2"}),
            )
            .await
            .unwrap();
        assert_eq!(made["workspace"]["workspace_id"], json!(pane));
        let list = app
            .call("worktree.list", json!({"cwd":repo}))
            .await
            .unwrap();
        let held: Vec<(&str, Option<&str>)> = list["worktrees"]
            .as_array()
            .unwrap()
            .iter()
            .map(|w| {
                (
                    w["branch"].as_str().unwrap(),
                    w["open_workspace_id"].as_str(),
                )
            })
            .collect();
        assert_eq!(held, [("w-1", None), ("w-2", Some(pane.as_str()))]);
        // The address now names the new tree only; the old one stays on disk.
        remove(&app, &pane).await.unwrap();
        assert!(old.exists());
    }

    #[tokio::test]
    async fn a_close_by_name_takes_the_live_terminal_over_a_lost_one() {
        let d = tempfile::tempdir().unwrap();
        let core = fake_core(d.path()).await;
        let mut lost = terminal("t1", "/tree", fleet_labels(&[("fleet.name", "w-1")]));
        lost["pid"] = Value::Null;
        lost["reason"] = json!("holder_gone");
        put_terminal(&core, lost);
        put_terminal(
            &core,
            terminal("t2", "/tree", fleet_labels(&[("fleet.name", "w-1")])),
        );
        let app = backend(&core, d.path());
        app.call("workspace.close", json!({"workspace_id":"w-1"}))
            .await
            .unwrap();
        assert_eq!(requests(&core, "terminal.kill")[0]["terminal"], "t2");
    }

    fn silent(core: &FakeCore, kind: &str, screen: &str) {
        put_terminal(
            core,
            terminal(
                "t1",
                "/tree",
                fleet_labels(&[("fleet.name", "w-1"), ("fleet.kind", kind)]),
            ),
        );
        core.state.lock().unwrap().screen = Some(screen.into());
    }

    #[tokio::test]
    async fn an_agent_that_reports_nothing_is_typed_to_only_at_an_empty_prompt() {
        let d = tempfile::tempdir().unwrap();
        let core = fake_core(d.path()).await;
        let app = backend(&core, d.path());
        let boxed = format!("{0}\n❯ half a line\n{0}\n", "─".repeat(20));
        for (kind, screen) in [
            ("codex", "› half a line\n"),
            ("codex", "$ \n"),
            ("claude", boxed.as_str()),
            ("cursor", "› \n"),
        ] {
            silent(&core, kind, screen);
            let err = app
                .call("agent.prompt", json!({"target":"w-1","text":"brief"}))
                .await
                .unwrap_err();
            assert!(err.downcast_ref::<NotTaken>().is_some(), "{err:#}");
            assert!(format!("{err:#}").contains("nothing was typed"), "{err:#}");
        }
        // A fresh claude's empty box, its faint example as plain text shows it.
        let fresh = format!(
            "{0}\n❯ Try \"how do I log an error?\"\n{0}\n",
            "─".repeat(20)
        );
        silent(&core, "claude", &fresh);
        let err = app
            .call("agent.prompt", json!({"target":"w-1","text":"brief"}))
            .await
            .unwrap_err();
        assert!(format!("{err:#}").contains("before 2.1.295"), "{err:#}");
        assert!(requests(&core, "terminal.send").is_empty());

        // The other two that take a brief off the screen, fresh.
        let rule = "─".repeat(20);
        for (kind, screen) in [
            ("agy", format!("{rule}\n>\n{rule}\n? for shortcuts\n")),
            (
                "devin",
                format!(
                    "{rule}\n❭ Ask Devin to build features, fix bugs, or work on your code\n{rule}\n\
                     SWE-2.1 Medium · bypass\n"
                ),
            ),
        ] {
            assert!(crate::program::screen::waits_empty(kind, &screen), "{kind}");
        }

        silent(&core, "codex", "› \n");
        let list = app.call("agent.list", json!({})).await.unwrap();
        assert_eq!(list["agents"][0]["agent"], "codex");
        assert_eq!(list["agents"][0]["agent_status"], "idle");
        app.call("agent.prompt", json!({"target":"w-1","text":"brief"}))
            .await
            .unwrap();
        let sent = requests(&core, "terminal.send");
        assert_eq!(sent.len(), 1);
        assert!(sent[0].get("if").is_none(), "Core knows no state to guard");
    }

    #[tokio::test]
    async fn a_silent_agents_turn_is_proved_and_told_off_its_screen() {
        let d = tempfile::tempdir().unwrap();
        let core = fake_core(d.path()).await;
        let app = backend(&core, d.path());
        silent(&core, "codex", "› \n");
        // The screen as it was is no proof of a turn.
        let err = app
            .call(
                "agent.prompt",
                json!({"target":"w-1","text":"brief","wait":{"until":["idle"],"timeout_ms":100}}),
            )
            .await
            .unwrap_err();
        assert!(format!("{err:#}").contains("timeout"), "{err:#}");

        let mut sub = app
            .subscribe(&json!([{"type":"pane.agent_status_changed","pane_id":"t1"}]))
            .await
            .unwrap();
        let mut next = async || -> Value {
            let line = tokio::time::timeout(Duration::from_secs(10), sub.next()).await;
            serde_json::from_str(&line.unwrap().unwrap()).unwrap()
        };
        assert_eq!(next().await["data"]["agent_status"], "idle");
        core.state.lock().unwrap().screen =
            Some("• Working (3s • esc to interrupt)\n\n› \n".into());
        assert_eq!(next().await["data"]["agent_status"], "working");
    }

    #[tokio::test]
    async fn a_turn_shorter_than_the_feeds_look_is_typed_once() {
        let d = tempfile::tempdir().unwrap();
        let core = fake_core(d.path()).await;
        let app = backend(&core, d.path());
        silent(&core, "codex", "› \n");
        let state = core.state.clone();
        tokio::spawn(async move {
            while !state
                .lock()
                .unwrap()
                .requests
                .iter()
                .any(|(m, _)| m == "terminal.send")
            {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            state.lock().unwrap().screen = Some("• Working (1s • esc to interrupt)\n\n› \n".into());
            tokio::time::sleep(Duration::from_millis(800)).await;
            state.lock().unwrap().screen = Some("› \n".into());
        });
        app.call(
            "agent.prompt",
            json!({"target":"w-1","text":"brief","wait":{"until":["working"],"timeout_ms":10_000}}),
        )
        .await
        .unwrap();
        assert_eq!(requests(&core, "terminal.send").len(), 1);
    }

    #[tokio::test]
    async fn a_tree_map_that_cannot_be_saved_leaves_no_terminal_behind() {
        let d = tempfile::tempdir().unwrap();
        let repo = repo(d.path());
        let core = fake_core(d.path()).await;
        let app = backend(&core, d.path());
        // The save's temporary file cannot be written.
        std::fs::create_dir(app.trees_file.with_extension("tmp")).unwrap();
        app.call(
            "worktree.create",
            json!({"cwd":repo,"branch":"w-1","base":"HEAD","label":"w-1"}),
        )
        .await
        .unwrap_err();
        assert_eq!(requests(&core, "terminal.kill").len(), 1);
        assert!(!repo.join(".worktree/w-1").exists());

        // An older record of the next address makes a new workspace save the map.
        let next = format!("t{}", core.state.lock().unwrap().next + 1);
        app.trees.lock().unwrap().insert(
            "/gone".into(),
            Tree {
                pane: Some(next.clone()),
                repo: "/gone".into(),
                path: "/gone".into(),
                branch: "old".into(),
                label: "old".into(),
            },
        );
        app.call("workspace.create", json!({"cwd":repo,"label":"w-2"}))
            .await
            .unwrap_err();
        assert_eq!(
            requests(&core, "terminal.kill")[1]["terminal"],
            next.as_str()
        );
    }

    #[tokio::test]
    async fn a_pane_is_read_only_as_this_fleets_agent_of_that_name() {
        use crate::mux::view::{Output, View};
        let d = tempfile::tempdir().unwrap();
        let core = fake_core(d.path()).await;
        silent(&core, "codex", "a line\n› \n");
        let find = |instance, name| View::herdr_app(&core.socket, instance, "t1", name);
        assert!(find("other", "w-1").await.is_err());
        assert!(find("inst", "w-2").await.is_err());
        let view = find("inst", "w-1").await.unwrap();
        assert!(view.only_reads() && !view.takes_typing());
        for said in [
            view.text("x").await,
            view.paste("x").await,
            view.key("up").await,
        ] {
            assert!(said.unwrap_err().contains("only read"));
        }
        assert!(requests(&core, "terminal.send").is_empty());

        let mut stream = view.stream((80, 24)).await.unwrap();
        let Output::Frame(frame) = stream.next().await else {
            panic!("no frame");
        };
        assert!(frame.contains("terminal.frame"), "{frame}");
        // Core restarting: one list that cannot be read ends nothing.
        core.state.lock().unwrap().raw_answer = Some((
            "terminal.list".into(),
            json!({"jsonrpc":"2.0","id":"fleet","result":{}}),
        ));
        assert!(view.size(|_| None).await.is_ok());
        assert!(view.occupied(None).await.is_ok());
        assert!(find("inst", "w-1").await.is_err(), "no proof, no view");
        core.state.lock().unwrap().raw_answer = None;
        core.state.lock().unwrap().terminals.clear();
        assert!(view.size(|_| None).await.is_err());
    }
}
