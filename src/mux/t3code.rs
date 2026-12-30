//! T3 Code behind the multiplexer port (`mux.rs`): herdr's vocabulary answered through T3 Code's
//! MCP endpoint (`<url>/mcp`, the tools `t3 thread` itself uses), in herdr's reply shape. The
//! research is `docs/mux-t3code.md`; this is its first version.
//!
//! T3 Code runs the agents itself, in no terminal: a pane here is a T3 thread, its screen the
//! thread's transcript, its state the thread's run status. There is no shell, no pid and no key
//! press, so `pane.process_info` and every key but an interrupt fail as `unknown_method`
//! (`Mux::has_shell` is false: the spawn skips the shell setup lines it would type).
//!
//! **The ledger is the only proof of ours.** T3 Code stores no label on a thread, and the person's
//! own threads sit in the same list. The host records every thread its own launch made in a file
//! (`Ledger`), before the launch and again with the thread's id; it reads, sends to, interrupts and
//! archives only threads in it (#902). The title prefix `fleet:<name>` is for the person's eyes.
//! A pane's id is the ledger key, which is also the launch's `clientRequestId`.
//!
//! No events: presence is the shared poller's diffs (`mux::feed`) over `t3_thread_list`.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::sync::watch;

use crate::mux::NotTaken;
use crate::mux::Question;
use crate::mux::{CALL_TIMEOUT, Feed, Pane, Panes, Shot, WAIT_POLL, acted};
use crate::program::{self, Program};

/// The title a fleet thread carries before its fleet name.
const TITLE_PREFIX: &str = "fleet:";
/// The MCP protocol version the server answered `initialize` with when this was written.
const MCP_VERSION: &str = "2025-06-18";
/// How many of a thread's newest items `pane.read` renders, and a failure is looked for in.
const READ_ITEMS: u64 = 40;
/// How long a spawn watches a run that is still going before it takes the agent for started. A
/// signed-out Claude failed 1.3 s after the send on 0.1.17.
const FIRST_RUN_WATCH: Duration = Duration::from_millis(if cfg!(test) { 200 } else { 15_000 });
/// How long a sent brief may take to start a run at all.
const FIRST_RUN_START: Duration = Duration::from_millis(if cfg!(test) { 400 } else { 30_000 });
/// The most one request to T3 Code may take.
const HTTP_TIMEOUT: Duration = if cfg!(test) {
    Duration::from_secs(2)
} else {
    CALL_TIMEOUT
};
/// The most of T3 Code's reason the fleet repeats.
const REASON_CHARS: usize = 500;

/// The mark on a call T3 Code never answered (not reached, or timed out), apart from one it
/// answered with a refusal: the next call of a pass would only wait as long again.
#[derive(Debug)]
pub(super) struct Unanswered;

impl std::fmt::Display for Unanswered {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("T3 Code did not answer")
    }
}

/// What one pass over the threads found: by pane, `Some` the reason of a failed run not on
/// record yet, `None` a latest run that did not fail; and why the pass ended early.
pub(crate) type RunFailures = (Vec<(String, Option<String>)>, Option<anyhow::Error>);

/// What became of a thread's first run, watched after its brief was sent.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum FirstRun {
    /// It ended without failing, asks for something, or still runs after the watch.
    Started,
    /// It failed, with T3 Code's reason.
    Failed(String),
    /// No run started.
    Never,
}

/// Where a ledger entry stands. One value, one table (`can_become`); the thread's id sits on the
/// states that have one. `Reserved` is a pane the host asked for (`workspace.create`) that has no
/// thread yet.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub(crate) enum Life {
    Reserved,
    Open {
        thread: String,
    },
    /// The stop was asked; the archive may still be due.
    Closing {
        thread: String,
    },
    Closed,
}

impl Life {
    /// The moves a writer may make; any other is refused, and an older attempt's late write
    /// (a `Closed` entry made `Open` again) is one of them.
    fn can_become(&self, to: &Life) -> bool {
        match (self, to) {
            (Life::Reserved, Life::Open { .. } | Life::Closing { .. } | Life::Closed) => true,
            (Life::Open { thread: a }, Life::Closing { thread: b }) => a == b,
            (Life::Open { .. } | Life::Closing { .. }, Life::Closed) => true,
            _ => false,
        }
    }

    fn thread(&self) -> Option<&str> {
        match self {
            Life::Open { thread } | Life::Closing { thread } => Some(thread),
            _ => None,
        }
    }
}

/// One pane the fleet made.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Entry {
    /// The pane id, and the launch's `clientRequestId`.
    key: String,
    #[serde(default)]
    name: Option<String>,
    /// The agent program, as `agent.start` named it.
    #[serde(default)]
    kind: Option<String>,
    /// The directory the thread works in.
    #[serde(default)]
    cwd: String,
    /// The worktree the fleet made for it with `worktree.create`, the only kind `worktree.remove`
    /// may remove.
    #[serde(default)]
    tree: Option<String>,
    /// The `t3_thread_launch` arguments, stored before the call: T3 answers a repeated launch of
    /// one `clientRequestId` with the same thread, so a launch whose answer was lost is found again
    /// by sending these once more.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    launch: Option<Value>,
    life: Life,
}

#[derive(Default, Serialize, Deserialize)]
struct LedgerFile {
    #[serde(default)]
    entries: Vec<Entry>,
}

/// The file of everything the fleet launched through T3 Code, for one instance.
pub(crate) struct Ledger {
    path: PathBuf,
    entries: Mutex<Vec<Entry>>,
}

impl Ledger {
    pub(crate) fn load(path: &Path) -> Result<Self> {
        let entries = match std::fs::read_to_string(path) {
            Ok(s) => {
                serde_json::from_str::<LedgerFile>(&s)
                    .with_context(|| format!("{}: not a t3code ledger", path.display()))?
                    .entries
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Vec::new(),
            Err(e) => return Err(e).with_context(|| format!("read {}", path.display())),
        };
        Ok(Self {
            path: path.to_path_buf(),
            entries: Mutex::new(entries),
        })
    }

    fn save(&self, entries: &[Entry]) -> Result<()> {
        if let Some(d) = self.path.parent() {
            std::fs::create_dir_all(d).with_context(|| format!("create {}", d.display()))?;
        }
        let tmp = self.path.with_extension("tmp");
        let body = serde_json::to_vec_pretty(&LedgerFile {
            entries: entries.to_vec(),
        })?;
        {
            use std::io::Write;
            let mut f =
                std::fs::File::create(&tmp).with_context(|| format!("write {}", tmp.display()))?;
            f.write_all(&body)
                .and_then(|()| f.sync_all())
                .with_context(|| format!("write {}", tmp.display()))?;
        }
        std::fs::rename(&tmp, &self.path).with_context(|| format!("write {}", self.path.display()))
    }

    pub(crate) fn snapshot(&self) -> Vec<Entry> {
        self.entries.lock().unwrap().clone()
    }

    fn add(&self, e: Entry) -> Result<()> {
        let mut all = self.entries.lock().unwrap();
        all.push(e);
        self.save(&all)
    }

    /// The entry `target` names: its key, its thread's id, or the fleet name of a live one.
    fn find(&self, target: &str) -> Option<Entry> {
        let all = self.entries.lock().unwrap();
        all.iter()
            .find(|e| e.key == target || e.life.thread() == Some(target))
            .or_else(|| {
                all.iter().find(|e| {
                    e.name.as_deref() == Some(target) && matches!(e.life, Life::Open { .. })
                })
            })
            .cloned()
    }

    /// The fleet name of the agent in `thread`, empty for one not named yet; `None` when the
    /// fleet runs no such thread.
    pub(crate) fn agent_in(&self, thread: &str) -> Option<String> {
        let all = self.entries.lock().unwrap();
        let entry = all.iter().find(|e| e.life.thread() == Some(thread));
        entry.map(|e| e.name.clone().unwrap_or_default())
    }

    /// Changes the fields of `key`'s entry other than its life.
    fn edit(&self, key: &str, f: impl FnOnce(&mut Entry)) -> Result<()> {
        let mut all = self.entries.lock().unwrap();
        let e = all.iter_mut().find(|e| e.key == key).context("no entry")?;
        f(e);
        self.save(&all)
    }

    /// `key`'s entry moves to `to` if the table lists the move.
    fn advance(&self, key: &str, to: Life) -> Result<()> {
        let mut all = self.entries.lock().unwrap();
        let e = all
            .iter_mut()
            .find(|e| e.key == key)
            .with_context(|| format!("t3code ledger: no entry {key}"))?;
        if !e.life.can_become(&to) {
            bail!(
                "t3code ledger: {key} may not go from {:?} to {to:?}",
                e.life
            );
        }
        e.life = to;
        self.save(&all)
    }
}

/// herdr's word for a thread's state. A finished run is `done` (herdr's "worked, not yet looked
/// at"), so a prompt that ran between two polls is still seen to have taken. A failed run is
/// `idle`: nothing was finished, the thread takes a new message, and why it failed is read
/// apart (`run_failures`).
fn status_of(status: &str, waiting_for_input: bool) -> &'static str {
    if waiting_for_input {
        return "blocked";
    }
    match status {
        "idle" => "idle",
        "waiting" => "blocked",
        "preparing" | "queued" | "starting" | "running" => "working",
        "completed" | "interrupted" | "cancelled" | "rolled_back" => "done",
        "failed" => "idle",
        _ => "unknown",
    }
}

/// [`status_of`] a thread as a list or a read gives it.
fn word_of(t: &Value) -> &'static str {
    status_of(
        t["status"].as_str().unwrap_or_default(),
        t["waitingForInput"] == json!(true) || t["pendingRequestCount"].as_u64() > Some(0),
    )
}

/// The panes of the ledger's open entries, from `t3_thread_list`'s threads. A thread the list does
/// not hold is left out here: `T3Code::poll` reads it before calling it gone. Only ledger entries
/// are ever read.
pub(crate) fn panes_from(entries: &[Entry], threads: &[Value]) -> Panes {
    let mut out = Panes::new();
    for e in entries {
        let (Life::Open { thread } | Life::Closing { thread }) = &e.life else {
            continue;
        };
        let Some(t) = threads.iter().find(|t| t["threadId"] == json!(thread)) else {
            continue;
        };
        out.insert(e.key.clone(), pane_of(e, t));
    }
    out
}

fn pane_of(e: &Entry, t: &Value) -> Pane {
    Pane {
        name: e.name.clone(),
        cwd: e.cwd.clone(),
        kind: e.kind.clone(),
        status: status_of(
            t["status"].as_str().unwrap_or_default(),
            t["waitingForInput"] == json!(true) || t["pendingRequestCount"].as_u64() > Some(0),
        ),
        server: 0,
    }
}

/// A chat that is not the fleet's, as `agent-fleet found` shows it (#2193): no text of it.
#[derive(Debug)]
pub(crate) struct Chat {
    pub id: String,
    pub program: String,
    pub title: Option<String>,
    pub folder: Option<String>,
    pub branch: Option<String>,
    pub status: &'static str,
    pub since: Option<chrono::DateTime<chrono::Utc>>,
    pub active: Option<chrono::DateTime<chrono::Utc>>,
    /// Its `runtimeMode`, when T3 Code says one: what it asks the person before doing.
    pub mode: Option<String>,
}

/// What `T3Code::chats` found.
#[derive(Debug, Default)]
pub(crate) struct Chats {
    pub listed: Vec<Chat>,
    /// The threads of this host's ledger, the fleet's own, each with the program it runs.
    pub own: Vec<(String, String)>,
    /// Why a chat that exists is not in `listed`.
    pub unread: Vec<String>,
}

/// A position past every item: a read after it answers the thread's facts and none of its text.
const PAST_THE_ITEMS: u64 = 1 << 40;

/// A thread's items as the plain text `pane.read` answers: oldest first, one block each.
pub(crate) fn render(items: &[Value]) -> String {
    let mut items: Vec<&Value> = items.iter().collect();
    items.sort_by_key(|i| i["position"].as_u64().unwrap_or(0));
    let mut out = String::new();
    for i in items {
        let who = match (i["type"].as_str(), i["createdBy"].as_str()) {
            (Some("user_message"), _) => "user",
            (Some("assistant_message"), _) => "assistant",
            (Some(t), _) => t,
            _ => "item",
        };
        for (label, text) in [("", &i["text"]), ("output: ", &i["commandOutput"])] {
            if let Some(t) = text.as_str().filter(|t| !t.is_empty()) {
                out.push_str(&format!("[{who}] {label}{t}\n"));
            }
        }
    }
    out
}

/// What `fleet.toml`'s `[t3code]` names, with where the ledger and the fleet's trees go.
#[derive(Clone, Debug)]
pub struct Settings {
    /// The server's address, `http://127.0.0.1:<port>`.
    pub url: String,
    /// A file holding the MCP bearer token (never the token itself in fleet.toml).
    pub token_file: PathBuf,
    /// The T3 Code project the fleet's threads live in: one repository.
    pub project: String,
    /// The host's data dir: the ledger and the fleet's worktrees go under it.
    pub data_dir: PathBuf,
}

/// T3 Code, through its MCP endpoint.
pub struct T3Code {
    settings: Settings,
    /// The fleet instance an agent's `agent-fleet` must be told (`spawn::pane_identity`).
    pub(crate) instance: String,
    pub(crate) ledger: Ledger,
    http: reqwest::Client,
    /// A token held in memory, used in place of the one in `Settings::token_file`.
    held: Option<String>,
    /// The MCP session id, once initialized.
    sid: tokio::sync::Mutex<Option<String>>,
    feed: OnceLock<watch::Sender<Shot>>,
}

impl std::fmt::Debug for T3Code {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.describe())
    }
}

/// A server answer that refused the call before acting: `NotTaken`, named herdr's way.
fn refused(tool: &str, code: &str, msg: &str) -> anyhow::Error {
    let code = match code {
        "not_found" | "thread_not_found" => "pane_not_found",
        c => c,
    };
    NotTaken(format!("t3code {tool}: {code}: {msg}")).into()
}

impl T3Code {
    pub fn new(settings: Settings, instance: &str) -> Result<Self> {
        let ledger = Ledger::load(&settings.data_dir.join("t3code-ledger.json"))?;
        Ok(Self {
            http: reqwest::Client::builder()
                .timeout(HTTP_TIMEOUT)
                .build()
                .context("http client")?,
            instance: instance.to_string(),
            ledger,
            settings,
            held: None,
            sid: tokio::sync::Mutex::new(None),
            feed: OnceLock::new(),
        })
    }

    /// The same server, asked with `token`, which stays in memory (#2227).
    pub(crate) fn holding(mut self, token: String) -> Self {
        self.held = Some(token);
        self
    }

    /// Starts a chat in the project of `folder` in the mode that asks, with `message` as its
    /// first: `t3 thread start` has no flag for the mode and gives full access.
    pub(crate) async fn launch_asking(
        &self,
        folder: &Path,
        title: &str,
        model: &str,
        message: &str,
    ) -> Result<Option<String>> {
        let projects = self.pages("t3_project_list", json!({}), "projects").await?;
        let project = projects
            .iter()
            // T3 Code may name the folder by its real path.
            .find(|p| {
                let real = |f: &Path| std::fs::canonicalize(f).unwrap_or_else(|_| f.into());
                p["workspaceRoot"]
                    .as_str()
                    .is_some_and(|root| real(Path::new(root)) == real(folder))
            })
            .and_then(|p| p["id"].as_str())
            .with_context(|| format!("T3 Code has no project for {}", folder.display()))?;
        let args = json!({
            "projectId": project,
            "title": title,
            "runtimeMode": "approval-required",
            "modelSelection": { "instanceId": "claudeAgent", "model": model },
            "message": message,
        });
        let launched = self.tool("t3_thread_launch", args).await?;
        Ok(launched["threadId"].as_str().map(str::to_string))
    }

    pub fn describe(&self) -> String {
        self.settings.url.clone()
    }

    /// One JSON-RPC post to `/mcp`; the answer's body and its `mcp-session-id`. A server that
    /// cannot be reached is `NotTaken`: nothing was sent.
    async fn post(&self, sid: Option<&str>, body: &Value) -> Result<(Value, Option<String>)> {
        let token = match &self.held {
            Some(token) => token.clone(),
            None => std::fs::read_to_string(&self.settings.token_file).map_err(|e| {
                NotTaken(format!(
                    "t3code: cannot read the token file {}: {e}",
                    self.settings.token_file.display()
                ))
            })?,
        };
        let mut req = self
            .http
            .post(format!("{}/mcp", self.settings.url.trim_end_matches('/')))
            .bearer_auth(token.trim())
            .header("accept", "application/json, text/event-stream")
            .header("mcp-protocol-version", MCP_VERSION)
            .json(body);
        if let Some(s) = sid {
            req = req.header("mcp-session-id", s);
        }
        // The text this post sends: the server's words must not give it back.
        let sent = body["params"]["arguments"]["message"].as_str();
        let sent: Vec<&str> = sent.into_iter().collect();
        let resp = req.send().await.map_err(|e| {
            let err = if e.is_connect() {
                anyhow::Error::from(NotTaken(format!(
                    "t3code: cannot reach {}: {e}",
                    self.settings.url
                )))
            } else {
                anyhow::anyhow!("t3code: {e}")
            };
            err.context(Unanswered)
        })?;
        let status = resp.status();
        let new_sid = resp
            .headers()
            .get("mcp-session-id")
            .and_then(|v| v.to_str().ok())
            .map(str::to_string);
        let text = resp
            .text()
            .await
            .context("t3code: read the answer")
            .context(Unanswered)?;
        if !status.is_success() {
            let e = anyhow::anyhow!(
                "t3code: HTTP {status}: {}",
                crate::cmdline::foreign(&text, &sent)
            );
            return Err(if status.as_u16() == 401 || status.as_u16() == 403 {
                NotTaken(format!("{e:#}")).into()
            } else {
                e
            });
        }
        // A server may answer as one SSE event; the last `data:` line is the reply.
        let json = text
            .lines()
            .rev()
            .find_map(|l| l.strip_prefix("data:"))
            .unwrap_or(&text);
        let v = serde_json::from_str(json.trim()).context("t3code: the answer is no JSON")?;
        Ok((v, new_sid))
    }

    /// The MCP session, started on first use.
    async fn session(&self) -> Result<String> {
        let mut g = self.sid.lock().await;
        if let Some(s) = g.as_ref() {
            return Ok(s.clone());
        }
        let (v, sid) = self
            .post(
                None,
                &json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {
                    "protocolVersion": MCP_VERSION, "capabilities": {},
                    "clientInfo": {"name": "agent-fleet", "version": crate::cmdline::VERSION}}}),
            )
            .await?;
        if v.get("error").is_some() {
            let e = &v["error"];
            let why = crate::cmdline::foreign(e["message"].as_str().unwrap_or("error"), &[]);
            return Err(NotTaken(format!("t3code initialize: {}: {why}", e["code"])).into());
        }
        let sid = sid.context("t3code: initialize gave no mcp-session-id")?;
        let _ = self
            .post(
                Some(&sid),
                &json!({"jsonrpc": "2.0", "method": "notifications/initialized"}),
            )
            .await;
        *g = Some(sid.clone());
        Ok(sid)
    }

    /// One tool call; its `structuredContent`. A failure the server states (`isError`, or a
    /// JSON-RPC error) is `NotTaken`: the tool refused. One more try with a fresh session when
    /// the server no longer knows ours.
    async fn tool(&self, name: &str, args: Value) -> Result<Value> {
        let message = args["message"].as_str().map(str::to_string);
        let typed: Vec<&str> = message.as_deref().into_iter().collect();
        let mut retried = false;
        loop {
            let sid = self.session().await?;
            let sent = self
                .post(
                    Some(&sid),
                    &json!({"jsonrpc": "2.0", "id": 2, "method": "tools/call",
                        "params": {"name": name, "arguments": args}}),
                )
                .await;
            let v = match sent {
                Err(e) if !retried && format!("{e:#}").contains("HTTP 404") => {
                    *self.sid.lock().await = None;
                    retried = true;
                    continue;
                }
                other => other?.0,
            };
            if let Some(err) = v.get("error") {
                return Err(refused(
                    name,
                    "invalid_params",
                    &crate::cmdline::foreign(err["message"].as_str().unwrap_or("error"), &typed),
                ));
            }
            let r = &v["result"];
            if r["isError"] == json!(true) {
                let text = r["content"][0]["text"].as_str().unwrap_or("{}");
                let f: Value = serde_json::from_str(text).unwrap_or_default();
                return Err(refused(
                    name,
                    &crate::cmdline::foreign(f["code"].as_str().unwrap_or("failed"), &[]),
                    &crate::cmdline::foreign(f["message"].as_str().unwrap_or(text), &typed),
                ));
            }
            return Ok(r["structuredContent"].clone());
        }
    }

    /// Every thread of the fleet's project, newest first. An answer this reader cannot decode is
    /// an error, never a shorter list: a thread missing from the list is read as gone.
    async fn threads(&self) -> Result<Vec<Value>> {
        let args = json!({"projectId": self.settings.project, "includeSubagents": false});
        self.pages("t3_thread_list", args, "threads").await
    }

    /// Every item of the list `tool` answers under `of`, over its pages.
    async fn pages(&self, tool: &str, mut args: Value, of: &str) -> Result<Vec<Value>> {
        let mut out = Vec::new();
        let mut at = 0;
        args["limit"] = json!(100);
        loop {
            args["cursor"] = json!(at);
            let page = self.tool(tool, args.clone()).await?;
            let Some(items) = page[of].as_array() else {
                return Err(anyhow::anyhow!("{tool}: no {of} array in the answer"));
            };
            out.extend(items.iter().cloned());
            match &page["nextCursor"] {
                Value::Null => return Ok(out),
                c => {
                    let next = c
                        .as_u64()
                        .with_context(|| format!("{tool}: nextCursor {c} is not a number"))?;
                    // Else the same page is read for ever.
                    anyhow::ensure!(next > at, "{tool}: nextCursor {next} does not grow");
                    at = next;
                }
            }
        }
    }

    /// The chats of every project that this host's ledger does not hold. Reads only.
    pub(crate) async fn chats(&self) -> Result<Chats> {
        let own: Vec<(String, String)> = self
            .ledger
            .snapshot()
            .iter()
            .filter_map(|e| {
                let thread = e.life.thread()?.to_string();
                Some((thread, e.kind.clone().unwrap_or_default()))
            })
            .collect();
        let projects = self.pages("t3_project_list", json!({}), "projects").await?;
        let args = json!({"allProjects": true, "includeSubagents": false});
        let mut out = Vec::new();
        let mut unread = Vec::new();
        let threads = self.pages("t3_thread_list", args, "threads").await?;
        for (at, t) in threads.iter().enumerate() {
            let Some(id) = t["threadId"].as_str() else {
                return Err(anyhow::anyhow!("t3_thread_list: a thread with no id"));
            };
            if own.iter().any(|(o, _)| o == id) {
                continue;
            }
            let read = json!({"threadId": id, "afterPosition": PAST_THE_ITEMS, "limit": 1});
            let now = match self.tool("t3_thread_read", read).await {
                Ok(r) => r["thread"].clone(),
                Err(e) if crate::mux::mux_gone(&e, &["pane_not_found"]) => continue,
                // Each further read would only wait as long again.
                Err(e) if e.downcast_ref::<Unanswered>().is_some() => {
                    let left = threads.len() - at;
                    unread.push(format!("{left} chats not read: {e:#}"));
                    break;
                }
                Err(e) => {
                    unread.push(format!("chat {id} not read: {e:#}"));
                    continue;
                }
            };
            if now["archived"] == json!(true) {
                continue;
            }
            let text = |v: &Value| v.as_str().filter(|s| !s.is_empty()).map(str::to_string);
            let time = |v: &Value| v.as_str().and_then(|s| s.parse().ok());
            let root = || {
                let p = projects.iter().find(|p| p["id"] == t["projectId"])?;
                text(&p["workspaceRoot"])
            };
            let provider = text(&t["providerInstanceId"]).unwrap_or_default();
            let program = program::all()
                .iter()
                .find(|p| p.start.t3code == Some(provider.as_str()))
                .map_or(provider.clone(), |p| p.kind.to_string());
            out.push(Chat {
                id: id.to_string(),
                program,
                title: text(&t["title"]),
                folder: text(&now["worktreePath"]).or_else(root),
                branch: text(&now["branch"]),
                status: status_of(
                    t["status"].as_str().unwrap_or_default(),
                    t["waitingForInput"] == json!(true),
                ),
                since: time(&t["createdAt"]),
                active: time(&t["updatedAt"]),
                mode: text(&now["runtimeMode"]),
            });
        }
        Ok(Chats {
            listed: out,
            own,
            unread,
        })
    }

    /// The thread of an entry as the server holds it now: from the list when listed, else from
    /// `t3_thread_read`. `None` only on proof it is gone: archived, or not found (#902). A list
    /// that does not hold it proves nothing, and a read that fails any other way fails the call.
    async fn thread_now(&self, thread: &str, listed: &[Value]) -> Result<Option<Value>> {
        if let Some(t) = listed.iter().find(|t| t["threadId"] == json!(thread)) {
            return Ok(Some(t.clone()));
        }
        match self
            .tool("t3_thread_read", json!({"threadId": thread, "limit": 1}))
            .await
        {
            Ok(r) if r["thread"]["archived"] == json!(true) => Ok(None),
            Ok(r) if r["thread"].is_object() => Ok(Some(r["thread"].clone())),
            Ok(_) => Err(anyhow::anyhow!("t3_thread_read: no thread in the answer")),
            Err(e) if crate::mux::mux_gone(&e, &["pane_not_found"]) => Ok(None),
            Err(e) => Err(e),
        }
    }

    /// herdr's word for the state of one thread, ledger or not (the coordinator's seat,
    /// `mux/joined.rs`); `None` only on proof the thread is gone.
    pub(super) async fn thread_status(&self, thread: &str) -> Result<Option<&'static str>> {
        Ok(self.thread_now(thread, &[]).await?.map(|t| word_of(&t)))
    }

    /// [`Self::thread_status`], and whether a run of the thread was ever begun. T3 Code says
    /// `idle` of a thread with no run alone; in herdr's words a failed run is `idle` too.
    pub(super) async fn first_turn(&self, thread: &str) -> Result<Option<(&'static str, bool)>> {
        Ok(self.thread_now(thread, &[]).await?.map(|t| {
            let begun = t["status"] != "idle" || t["latestRunId"].is_string();
            (word_of(&t), begun)
        }))
    }

    /// The MCP session the server holds for us: a restarted one knows none, and gives another.
    pub(super) async fn server(&self) -> Result<String> {
        self.session().await
    }

    /// Whether `pane`'s thread is still open on the server.
    pub(super) async fn lists(&self, pane: &str) -> Result<bool> {
        Ok(self.poll().await?.contains_key(pane))
    }

    async fn poll(&self) -> Result<Panes> {
        let entries = self.ledger.snapshot();
        let listed = self.threads().await?;
        let mut panes = panes_from(&entries, &listed);
        for e in &entries {
            let (Life::Open { thread } | Life::Closing { thread }) = &e.life else {
                continue;
            };
            if panes.contains_key(&e.key) {
                continue;
            }
            if let Some(t) = self.thread_now(thread, &listed).await? {
                panes.insert(e.key.clone(), pane_of(e, &t));
            }
        }
        Ok(panes)
    }

    /// The open entry `target` names, with its thread.
    fn open(&self, target: &str) -> Result<(Entry, String)> {
        let Some(e) = self.ledger.find(target) else {
            return Err(NotTaken(format!(
                "pane_refused: {target} is no thread this host launched"
            ))
            .into());
        };
        match e.life.thread().map(str::to_string) {
            Some(t) if matches!(e.life, Life::Open { .. }) => Ok((e, t)),
            _ => Err(NotTaken(format!("pane_not_found: {target} is not an open thread")).into()),
        }
    }

    /// herdr's word for the thread of `key`, with T3 Code's own status of it.
    async fn state_of(&self, key: &str) -> Result<(&'static str, String)> {
        let (e, thread) = self.open(key)?;
        let t = self
            .thread_now(&thread, &self.threads().await?)
            .await?
            .ok_or_else(|| NotTaken(format!("pane_not_found: thread {thread} is gone")))?;
        let status = t["status"].as_str().unwrap_or_default().to_string();
        Ok((pane_of(&e, &t).status, status))
    }

    /// Whether the thread of `key` has a question open, read now: what is sent into one with a
    /// question answers it (#2227). The list says `waitingForInput` and a read says
    /// `pendingRequestCount` (seen on 0.1.17): one of them must say there is none.
    pub(crate) async fn question(&self, key: &str) -> Question {
        let Ok((_, thread)) = self.open(key) else {
            return Question::Unread;
        };
        let Ok(listed) = self.threads().await else {
            return Question::Unread;
        };
        let Ok(Some(t)) = self.thread_now(&thread, &listed).await else {
            return Question::Unread;
        };
        let waiting = t["waitingForInput"].as_bool();
        let pending = t["pendingRequestCount"].as_u64();
        if waiting == Some(true) || pending > Some(0) || t["status"] == "waiting" {
            Question::Open
        } else if waiting == Some(false) || pending == Some(0) {
            Question::Clear
        } else {
            Question::Unread
        }
    }

    /// Whether a text sent to `thread` now would start its next turn and nothing else (the
    /// coordinator's seat, `mux/joined.rs`): proved only when the list says no question is
    /// waiting, the thread itself says no request is pending, and neither says it is at work.
    /// 0.1.17 gives each field in one of the two only; a missing one proves nothing.
    pub(super) async fn idle_proved(&self, thread: &str) -> Question {
        // Every project: the chat is in one of its own, and this reader was given none.
        let all = json!({"allProjects": true, "includeSubagents": false});
        let Ok(listed) = self.pages("t3_thread_list", all, "threads").await else {
            return Question::Unread;
        };
        let Some(listed) = listed.iter().find(|t| t["threadId"] == json!(thread)) else {
            return Question::Unread;
        };
        let Ok(read) = self
            .tool("t3_thread_read", json!({"threadId": thread, "limit": 1}))
            .await
        else {
            return Question::Unread;
        };
        let read = &read["thread"];
        let waiting = listed["waitingForInput"].as_bool();
        let pending = read["pendingRequestCount"].as_u64();
        if waiting == Some(true) || pending > Some(0) {
            return Question::Open;
        }
        let at_rest = |t: &Value| {
            matches!(
                status_of(t["status"].as_str().unwrap_or_default(), false),
                "idle" | "done"
            )
        };
        if !(waiting == Some(false) && pending == Some(0) && at_rest(listed) && at_rest(read)) {
            return Question::Unread;
        }
        // After a restart of the app a queued message stays unrun while the chat is at rest,
        // and runs, beside the new one, on the next send. Only the queue says it: a read's
        // `recentRuns` holds the newest run alone (seen on 0.1.17).
        // A queue that cannot be read is held the same way, so that a T3 Code with no such tool
        // is said and not only silent.
        let queue = json!({"action": "list", "threadId": thread});
        let queue = self.tool("t3_queue", queue).await;
        match queue
            .ok()
            .and_then(|q| q["items"].as_array().map(Vec::is_empty))
        {
            Some(true) => Question::Clear,
            _ => Question::Queued,
        }
    }

    /// Whether the server says `thread` is at work or waits for the person. False also when it
    /// does not answer: nothing is known then.
    pub(super) async fn at_work(&self, thread: &str) -> bool {
        let all = json!({"allProjects": true, "includeSubagents": false});
        let Ok(listed) = self.pages("t3_thread_list", all, "threads").await else {
            return false;
        };
        let Some(listed) = listed.iter().find(|t| t["threadId"] == json!(thread)) else {
            return false;
        };
        let busy = |t: &Value| {
            let status = t["status"].as_str().unwrap_or_default();
            let asks = t["waitingForInput"] == json!(true);
            matches!(status_of(status, asks), "working" | "blocked")
        };
        if busy(listed) {
            return true;
        }
        let Ok(read) = self
            .tool("t3_thread_read", json!({"threadId": thread, "limit": 1}))
            .await
        else {
            return false;
        };
        busy(&read["thread"]) || read["thread"]["pendingRequestCount"].as_u64() > Some(0)
    }

    /// Why the latest run of `thread` failed: the text of its `error` item, which only the
    /// `activity` view of a thread holds.
    async fn failure_reason(&self, thread: &str) -> Result<String> {
        let r = self
            .tool(
                "t3_thread_read",
                json!({"threadId": thread, "view": "activity", "limit": READ_ITEMS}),
            )
            .await?;
        let run = &r["thread"]["latestRunId"];
        let reason = r["items"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|i| i["type"] == "error" && i["runId"] == *run)
            .max_by_key(|i| i["position"].as_u64())
            .and_then(|i| i["text"].as_str())
            .unwrap_or("T3 Code gave no reason");
        Ok(reason.chars().take(REASON_CHARS).collect())
    }

    /// One pass over `panes` (the pane, whether its failure is on record): one list for all of
    /// them, and a read of a thread only for a failure not on record, or for a thread the list
    /// does not hold. A thread that is gone or refused is left out; a server that does not
    /// answer ends the pass.
    pub(crate) async fn run_failures(&self, panes: &[(String, bool)]) -> RunFailures {
        let mut out = Vec::new();
        let listed = match self.threads().await {
            Ok(l) => l,
            Err(e) => return (out, Some(e)),
        };
        for (pane, recorded) in panes {
            let Ok((_, thread)) = self.open(pane) else {
                continue;
            };
            let found = async {
                let Some(t) = self.thread_now(&thread, &listed).await? else {
                    return Ok(None);
                };
                Ok::<_, anyhow::Error>(match (t["status"] == "failed", recorded) {
                    (false, _) => Some(None),
                    (true, true) => None,
                    (true, false) => Some(Some(self.failure_reason(&thread).await?)),
                })
            };
            match found.await {
                Ok(Some(why)) => out.push((pane.clone(), why)),
                Ok(None) => {}
                Err(e) if e.downcast_ref::<Unanswered>().is_some() => return (out, Some(e)),
                Err(e) => eprintln!("agent-fleet host: {pane}: run not read: {e:#}"),
            }
        }
        (out, None)
    }

    /// Watches the run a just-sent brief started. A send is accepted before the provider is
    /// ever asked, so a run that cannot work (a signed-out Claude) fails only afterwards.
    pub(crate) async fn first_run(&self, target: &str) -> Result<FirstRun> {
        let (_, thread) = self.open(target)?;
        let sent = tokio::time::Instant::now();
        loop {
            let (word, status) = match self.state_of(target).await {
                Ok(s) => s,
                // One unanswered poll must not undo a spawn that may be fine.
                Err(_) if sent.elapsed() < FIRST_RUN_START => {
                    tokio::time::sleep(WAIT_POLL).await;
                    continue;
                }
                Err(e) => return Err(e),
            };
            if status == "failed" {
                let why = self.failure_reason(&thread).await;
                return Ok(FirstRun::Failed(why.unwrap_or_else(|e| {
                    format!("T3 Code's reason could not be read: {e:#}")
                })));
            }
            match word {
                "done" | "blocked" => return Ok(FirstRun::Started),
                "working" if sent.elapsed() >= FIRST_RUN_WATCH => return Ok(FirstRun::Started),
                "working" => {}
                _ if sent.elapsed() >= FIRST_RUN_START => return Ok(FirstRun::Never),
                _ => {}
            }
            tokio::time::sleep(WAIT_POLL).await;
        }
    }

    async fn wait_state(&self, target: &str, until: &Value, ms: u64) -> Result<()> {
        let until: Vec<&str> = until
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .collect();
        let deadline = tokio::time::Instant::now() + Duration::from_millis(ms);
        loop {
            let last = match self.state_of(target).await {
                Ok((s, _)) if until.contains(&s) => return Ok(()),
                // A send whose run failed was taken all the same: it is not sent again.
                Ok((_, status)) if status == "failed" && until.contains(&"done") => return Ok(()),
                Ok((s, _)) => anyhow::anyhow!("{target} is {s}"),
                Err(e) => e,
            };
            if tokio::time::Instant::now() >= deadline {
                return Err(last.context(format!("timeout: not {until:?} after {ms} ms")));
            }
            tokio::time::sleep(WAIT_POLL).await;
        }
    }

    pub(super) async fn transcript(&self, thread: &str) -> Result<String> {
        let r = self
            .tool(
                "t3_thread_read",
                json!({"threadId": thread, "limit": READ_ITEMS}),
            )
            .await?;
        Ok(render(r["items"].as_array().map_or(&[][..], Vec::as_slice)))
    }

    async fn send(&self, thread: &str, text: &str) -> Result<()> {
        self.tool(
            "t3_thread_send",
            json!({"threadId": thread, "message": text, "mode": "auto"}),
        )
        .await
        .map(|_| ())
    }

    /// Stops and archives the thread of `key`, and ends the entry. Only a ledger entry is ever
    /// stopped; one already closing is finished.
    async fn close(&self, key: &str) -> Result<()> {
        let Some(e) = self.ledger.find(key).filter(|e| e.key == key) else {
            return Err(NotTaken(format!(
                "pane_refused: {key} is no thread this host launched"
            ))
            .into());
        };
        let thread = match &e.life {
            Life::Closed => {
                return Err(NotTaken(format!("pane_not_found: {key} is closed")).into());
            }
            Life::Reserved => return self.close_reserved(&e).await,
            Life::Open { thread } => {
                self.ledger.advance(
                    key,
                    Life::Closing {
                        thread: thread.clone(),
                    },
                )?;
                thread.clone()
            }
            Life::Closing { thread } => thread.clone(),
        };
        self.stop_and_archive(&thread).await?;
        self.ledger.advance(key, Life::Closed)
    }

    /// Interrupt with stop, then archive. Stored as closing: from here a failure is not `NotTaken`.
    /// A thread with no run to stop (`no_active_run`, the normal case for a finished agent) is
    /// archived all the same; one gone already is as good.
    async fn stop_and_archive(&self, thread: &str) -> Result<()> {
        match self
            .tool(
                "t3_thread_interrupt",
                json!({"threadId": thread, "stop": true}),
            )
            .await
        {
            Ok(_) => {}
            Err(e) if crate::mux::mux_gone(&e, &["no_active_run"]) => {}
            Err(e) if crate::mux::mux_gone(&e, &["pane_not_found"]) => return Ok(()),
            Err(e) => return Err(acted(e)),
        }
        match self
            .tool(
                "t3_thread_organize",
                json!({"threadId": thread, "action": "archive"}),
            )
            .await
        {
            Ok(_) => Ok(()),
            Err(e) if crate::mux::mux_gone(&e, &["pane_not_found"]) => Ok(()),
            Err(e) => Err(acted(e)),
        }
    }

    /// A reserved entry whose launch was tried may have a thread the host never saw (it stopped
    /// before it stored the answer). Sending the stored launch again returns that thread, or makes
    /// none when the server refuses it; the thread found is stopped and archived.
    async fn close_reserved(&self, e: &Entry) -> Result<()> {
        if let Some(args) = &e.launch {
            match self.tool("t3_thread_launch", args.clone()).await {
                Ok(r) => {
                    let thread = r["threadId"]
                        .as_str()
                        .context("t3_thread_launch: no threadId")
                        .map_err(acted)?
                        .to_string();
                    self.ledger.advance(
                        &e.key,
                        Life::Closing {
                            thread: thread.clone(),
                        },
                    )?;
                    self.stop_and_archive(&thread).await?;
                }
                // Refused: no thread exists to leave behind.
                Err(err) if err.downcast_ref::<NotTaken>().is_some() => {}
                Err(err) => return Err(acted(err)),
            }
        }
        self.ledger.advance(&e.key, Life::Closed)
    }

    /// herdr's agent record of a pane.
    fn info(key: &str, p: &Pane) -> Value {
        json!({
            "pane_id": key,
            "name": p.name,
            "agent": p.kind,
            "agent_status": p.status,
            "cwd": p.cwd,
            "workspace_id": p.cwd,
        })
    }

    async fn pane(&self, target: &str) -> Result<(String, Pane)> {
        let (e, _) = self.open(target)?;
        let panes = self.poll().await?;
        match panes.get(&e.key) {
            Some(p) => Ok((e.key, p.clone())),
            None => Err(NotTaken(format!("pane_not_found: {target} is not listed")).into()),
        }
    }

    fn reserve(&self, cwd: &str, tree: Option<&str>) -> Result<String> {
        let key = format!("fleet-{}-{}", self.instance, ulid::Ulid::new());
        self.ledger.add(Entry {
            key: key.clone(),
            name: None,
            kind: None,
            cwd: cwd.to_string(),
            tree: tree.map(str::to_string),
            launch: None,
            life: Life::Reserved,
        })?;
        Ok(key)
    }

    /// The provider instance and model a fleet agent kind starts as: the model from the profile's
    /// `--model`, else the first one the server lists for the provider.
    async fn provider_for(&self, kind: &str, args: &[String]) -> Result<(&'static str, String)> {
        let program = Path::new(kind)
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let Some(instance) = Program::of(&program).and_then(|p| p.start.t3code) else {
            let started = program::all().iter().filter(|p| p.start.t3code.is_some());
            let started: Vec<&str> = started.map(|p| p.kind).collect();
            return Err(NotTaken(format!(
                "unsupported_program: t3code starts {}, not {program}",
                started.join(" and ")
            ))
            .into());
        };
        if let Some(m) = args
            .windows(2)
            .find(|w| w[0] == "--model" || w[0] == "-m")
            .map(|w| w[1].clone())
        {
            return Ok((instance, m));
        }
        let caps = self.tool("orchestrator_capabilities", json!({})).await?;
        caps["providers"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|p| p["providerInstanceId"] == json!(instance))
            .and_then(|p| p["models"][0]["id"].as_str())
            .map(|m| (instance, m.to_string()))
            .ok_or_else(|| {
                NotTaken(format!("no_model: t3code lists no model for {instance}")).into()
            })
    }

    /// `worktree.create`: a plain `git worktree`, as tmux makes its trees, under the host's data
    /// dir; the pane is reserved for it. A failure after git acted takes the tree back.
    async fn worktree_create(&self, p: &Value) -> Result<Value> {
        let s = |k: &str| p[k].as_str().unwrap_or_default();
        let (checkout, branch) = (Path::new(s("cwd")), s("branch"));
        let repo = checkout
            .file_name()
            .map_or("repo".into(), |r| r.to_string_lossy().into_owned());
        let path = p["path"].as_str().map(PathBuf::from).unwrap_or_else(|| {
            self.settings
                .data_dir
                .join("t3code-trees")
                .join(repo)
                .join(branch.replace('/', "-"))
        });
        let tree = path.to_string_lossy().into_owned();
        if let Some(d) = path.parent() {
            std::fs::create_dir_all(d).with_context(|| format!("create {}", d.display()))?;
        }
        let base = Some(s("base")).filter(|b| !b.is_empty()).unwrap_or("HEAD");
        crate::git::text(checkout, &["worktree", "add", &tree, "-b", branch, base]).await?;
        let tree = crate::scan::real(&tree);
        match self.reserve(&tree, Some(&tree)) {
            Ok(key) => Ok(json!({
                "root_pane": { "pane_id": key },
                "workspace": { "workspace_id": tree },
                "worktree": { "path": tree },
            })),
            Err(e) => {
                for args in [
                    // lint-allow(proof): takes back the tree this very call made a moment ago, as tmux's `unmake` does
                    &["worktree", "remove", "--force", tree.as_str()][..],
                    &["branch", "-D", branch][..],
                ] {
                    let _ = crate::git::text(checkout, args).await;
                }
                Err(acted(e))
            }
        }
    }

    /// One herdr method, answered by T3 Code.
    pub async fn call(self: &Arc<Self>, method: &str, p: Value) -> Result<Value> {
        let s = |k: &str| p[k].as_str().unwrap_or_default().to_string();
        match method {
            "ping" => {
                let projects = self.tool("t3_project_list", json!({})).await?;
                let there = projects["projects"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .any(|pr| {
                        pr["id"] == json!(self.settings.project)
                            || pr["projectId"] == json!(self.settings.project)
                    });
                if !there {
                    return Err(NotTaken(format!(
                        "t3code: project {} is not on the server",
                        self.settings.project
                    ))
                    .into());
                }
                Ok(json!({ "protocol": crate::mux::HERDR_PROTOCOL }))
            }
            "agent.list" => {
                let agents: Vec<Value> = self
                    .poll()
                    .await?
                    .iter()
                    .filter(|(_, p)| p.kind.is_some() || p.name.is_some())
                    .map(|(k, p)| Self::info(k, p))
                    .collect();
                Ok(json!({ "agents": agents }))
            }
            "agent.get" => {
                let (k, pane) = self.pane(&s("target")).await?;
                Ok(json!({ "agent": Self::info(&k, &pane) }))
            }
            "agent.rename" => {
                let (e, thread) = self.open(&s("target"))?;
                let name = s("name");
                self.tool(
                    "t3_thread_update",
                    json!({"threadId": thread, "action": "rename", "title": format!("{TITLE_PREFIX}{name}")}),
                )
                .await?;
                self.ledger
                    .edit(&e.key, |e| e.name = Some(name))
                    .map_err(acted)?;
                Ok(json!({}))
            }
            "workspace.create" => {
                let cwd = s("cwd");
                let key = self.reserve(&cwd, None)?;
                Ok(json!({
                    "root_pane": { "pane_id": key },
                    "workspace": { "workspace_id": cwd, "worktree": { "checkout_path": cwd } },
                }))
            }
            "worktree.create" => self.worktree_create(&p).await,
            "agent.start" => {
                let (key, name, kind) = (s("pane_id"), s("name"), s("kind"));
                let e = self
                    .ledger
                    .find(&key)
                    .filter(|e| e.key == key && e.life == Life::Reserved)
                    .ok_or_else(|| {
                        NotTaken(format!("agent_pane_busy: {key} is not a reserved pane"))
                    })?;
                let args: Vec<String> = p["args"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str)
                    .map(str::to_string)
                    .collect();
                let (instance, model) = self.provider_for(&kind, &args).await?;
                self.ledger
                    .edit(&key, |e| {
                        e.name = Some(name.clone());
                        e.kind = Some(kind.clone());
                    })
                    .map_err(acted)?;
                let launch = json!({
                    "projectId": self.settings.project,
                    "title": format!("{TITLE_PREFIX}{name}"),
                    "clientRequestId": key,
                    "modelSelection": { "instanceId": instance, "model": model },
                    "workspaceStrategy": { "type": "existing_worktree", "worktreePath": e.cwd },
                });
                // Stored before the call, so a launch whose answer is lost can be found again.
                self.ledger
                    .edit(&key, |e| e.launch = Some(launch.clone()))
                    .map_err(acted)?;
                let launched = self.tool("t3_thread_launch", launch).await?;
                // Launched: from here a failure is not `NotTaken`.
                let thread = launched["threadId"]
                    .as_str()
                    .context("t3_thread_launch: no threadId")
                    .map_err(acted)?
                    .to_string();
                self.ledger
                    .advance(&key, Life::Open { thread })
                    .map_err(acted)?;
                let (k, pane) = self.pane(&key).await.map_err(acted)?;
                Ok(json!({ "agent": Self::info(&k, &pane) }))
            }
            "agent.wait" => {
                let ms = p["timeout_ms"].as_u64().unwrap_or(30_000);
                self.wait_state(&s("target"), &p["until"], ms).await?;
                Ok(json!({}))
            }
            "agent.prompt" => {
                let (_, thread) = self.open(&s("target"))?;
                self.send(&thread, &s("text")).await?;
                // Sent: a failed wait from here on is not `NotTaken`, or a ring is sent twice.
                if p["wait"].is_object() {
                    let ms = p["wait"]["timeout_ms"].as_u64().unwrap_or(30_000);
                    self.wait_state(&s("target"), &p["wait"]["until"], ms)
                        .await
                        .map_err(acted)?;
                }
                Ok(json!({}))
            }
            "pane.send_input" => {
                let (_, thread) = self.open(&s("pane_id"))?;
                // Enter is what a send is; any other key has no meaning to a thread.
                let other = p["keys"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str)
                    .find(|k| *k != "enter");
                if let Some(k) = other {
                    return Err(NotTaken(format!(
                        "unknown_method: key {k} has no T3 Code equivalent"
                    ))
                    .into());
                }
                self.send(&thread, &s("text")).await?;
                Ok(json!({}))
            }
            "pane.send_keys" | "agent.send_keys" => {
                let target = if method == "pane.send_keys" {
                    "pane_id"
                } else {
                    "target"
                };
                let (_, thread) = self.open(&s(target))?;
                let keys: Vec<&str> = p["keys"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str)
                    .collect();
                // The one key a thread has: stop the turn.
                if keys.is_empty() || !keys.iter().all(|k| matches!(*k, "ctrl+c" | "escape")) {
                    return Err(NotTaken(format!(
                        "unknown_method: keys {keys:?} have no T3 Code equivalent"
                    ))
                    .into());
                }
                self.tool("t3_thread_interrupt", json!({"threadId": thread}))
                    .await?;
                Ok(json!({}))
            }
            "pane.read" | "agent.read" => {
                let target = if method == "pane.read" {
                    "pane_id"
                } else {
                    "target"
                };
                let (_, thread) = self.open(&s(target))?;
                Ok(json!({ "read": { "text": self.transcript(&thread).await? } }))
            }
            "pane.wait_for_output" => {
                let (_, thread) = self.open(&s("pane_id"))?;
                let marker = p["match"]["value"].as_str().unwrap_or_default();
                let ms = p["timeout_ms"].as_u64().unwrap_or(2_000);
                let deadline = tokio::time::Instant::now() + Duration::from_millis(ms);
                loop {
                    if self.transcript(&thread).await?.contains(marker) {
                        return Ok(json!({}));
                    }
                    if tokio::time::Instant::now() >= deadline {
                        bail!("timeout: {marker:?} not in {thread} after {ms} ms");
                    }
                    tokio::time::sleep(WAIT_POLL).await;
                }
            }
            "pane.close" => {
                self.close(&s("pane_id")).await?;
                Ok(json!({}))
            }
            // A workspace is its tree's thread: the pane close already closed the fleet's.
            "workspace.close" => Ok(json!({})),
            "worktree.remove" => {
                let tree = s("workspace_id");
                let entries: Vec<Entry> = self
                    .ledger
                    .snapshot()
                    .into_iter()
                    .filter(|e| e.tree.as_deref() == Some(tree.as_str()))
                    .collect();
                if entries.is_empty() {
                    return Err(NotTaken(format!(
                        "invalid_target: {tree} is no worktree the fleet made here"
                    ))
                    .into());
                }
                for e in &entries {
                    if e.life != Life::Closed {
                        match self.close(&e.key).await {
                            Err(e) if !crate::mux::mux_gone(&e, &["pane_not_found"]) => {
                                return Err(e);
                            }
                            _ => {}
                        }
                    }
                }
                let main = crate::mux::main_checkout(&tree).await.map_err(acted)?;
                // lint-allow(proof): only a tree in the ledger (made by this host's `worktree.create`) gets here; the retire's own proofs ran before it asked, as with tmux's `worktree.remove`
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
                Err(NotTaken(format!("unknown_method: {other} has no T3 Code equivalent")).into())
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
pub(crate) mod tests {
    use super::*;

    fn entry(key: &str, life: Life) -> Entry {
        Entry {
            key: key.into(),
            name: Some("w-1".into()),
            kind: Some("claude".into()),
            cwd: "/trees/w-1".into(),
            tree: None,
            launch: None,
            life,
        }
    }

    /// `t3_thread_list` as a T3 Code 0.1.17 answered it (fields this reader does not use dropped).
    const LIST: &str = r#"{"projectId":null,"currentThreadId":null,"nextCursor":null,"total":3,"threads":[
      {"threadId":"mcp:launch:aaa","projectId":"p","title":"fleet:w-1","createdBy":"agent","creationSource":"mcp","status":"completed","latestRunId":"run:1","waitingForInput":false},
      {"threadId":"thread-persons","projectId":"p","title":"fleet:w-9","createdBy":"user","creationSource":"web","status":"running","waitingForInput":false},
      {"threadId":"mcp:launch:bbb","projectId":"p","title":"fleet:w-2","createdBy":"agent","creationSource":"mcp","status":"running","waitingForInput":true}]}"#;

    /// `t3_thread_read`'s items for a thread that answered PONG, as recorded.
    const READ: &str = r#"{"items":[
      {"position":1,"createdBy":"agent","type":"assistant_message","status":"completed","text":"PONG","commandOutput":null},
      {"position":0,"createdBy":"agent","type":"user_message","status":"completed","text":"Reply with exactly the word PONG and nothing else."}]}"#;

    #[test]
    fn the_reader_lists_only_ledger_threads_and_maps_their_state() {
        let threads: Vec<Value> = serde_json::from_str::<Value>(LIST).unwrap()["threads"]
            .as_array()
            .unwrap()
            .clone();
        let entries = [
            entry(
                "k-a",
                Life::Open {
                    thread: "mcp:launch:aaa".into(),
                },
            ),
            entry(
                "k-b",
                Life::Open {
                    thread: "mcp:launch:bbb".into(),
                },
            ),
            // In the ledger, not on the server (archived): no pane.
            entry(
                "k-c",
                Life::Open {
                    thread: "mcp:launch:ccc".into(),
                },
            ),
            entry("k-d", Life::Reserved),
            entry("k-e", Life::Closed),
        ];
        let panes = panes_from(&entries, &threads);
        // The person's own thread is on the server and in no pane: it is not in the ledger.
        assert_eq!(
            panes.keys().map(String::as_str).collect::<Vec<_>>(),
            ["k-a", "k-b"]
        );
        assert_eq!(panes["k-a"].status, "done");
        assert_eq!(panes["k-b"].status, "blocked", "a question waits");
        assert_eq!(panes["k-a"].kind.as_deref(), Some("claude"));
        assert_eq!(panes["k-a"].name.as_deref(), Some("w-1"));
    }

    #[test]
    fn every_run_status_has_a_herdr_word() {
        for (s, w) in [
            ("idle", "idle"),
            ("preparing", "working"),
            ("queued", "working"),
            ("starting", "working"),
            ("running", "working"),
            ("waiting", "blocked"),
            ("completed", "done"),
            ("interrupted", "done"),
            ("failed", "idle"),
            ("cancelled", "done"),
            ("rolled_back", "done"),
            ("something new", "unknown"),
        ] {
            assert_eq!(status_of(s, false), w, "{s}");
        }
    }

    #[test]
    fn the_transcript_reads_oldest_first() {
        let v: Value = serde_json::from_str(READ).unwrap();
        assert_eq!(
            render(v["items"].as_array().unwrap()),
            "[user] Reply with exactly the word PONG and nothing else.\n[assistant] PONG\n"
        );
    }

    #[test]
    fn a_closed_entry_never_opens_again_and_only_the_tables_moves_are_made() {
        let d = tempfile::tempdir().unwrap();
        let l = Ledger::load(&d.path().join("l.json")).unwrap();
        l.add(entry("k", Life::Reserved)).unwrap();
        let open = Life::Open { thread: "t".into() };
        l.advance("k", open.clone()).unwrap();
        // A late event of an older attempt: another thread cannot be closed under this entry.
        assert!(
            l.advance(
                "k",
                Life::Closing {
                    thread: "other".into()
                }
            )
            .is_err()
        );
        l.advance("k", Life::Closing { thread: "t".into() })
            .unwrap();
        assert!(
            l.advance("k", open.clone()).is_err(),
            "closing is not undone"
        );
        l.advance("k", Life::Closed).unwrap();
        assert!(l.advance("k", open).is_err(), "closed stays closed");
        assert!(l.advance("k", Life::Reserved).is_err());
        // It was saved, and a new host reads it.
        let again = Ledger::load(&d.path().join("l.json")).unwrap();
        assert_eq!(again.snapshot()[0].life, Life::Closed);
    }

    #[test]
    fn an_old_ledger_without_the_newer_fields_still_loads() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("l.json");
        std::fs::write(
            &p,
            r#"{"entries":[{"key":"k","life":{"state":"reserved"}}]}"#,
        )
        .unwrap();
        let l = Ledger::load(&p).unwrap();
        assert_eq!(l.snapshot()[0].cwd, "");
        std::fs::write(&p, "not json").unwrap();
        assert!(Ledger::load(&p).is_err(), "a broken ledger is no empty one");
    }

    /// A loopback stand-in for T3 Code's `/mcp`: answers each tool from a table, records calls.
    async fn stub(
        answers: Vec<(&'static str, Value)>,
    ) -> (String, Arc<Mutex<Vec<(String, Value)>>>) {
        serve(move |name, _| {
            let found = answers.iter().find(|(n, _)| *n == name);
            found.map(|(_, v)| v.clone())
        })
        .await
    }

    type Answer = dyn Fn(&str, &Value) -> Option<Value> + Send + Sync;

    /// `stub` with each answer made when it is asked for.
    pub(crate) async fn serve(
        answer: impl Fn(&str, &Value) -> Option<Value> + Send + Sync + 'static,
    ) -> (String, Arc<Mutex<Vec<(String, Value)>>>) {
        use axum::{Router, extract::State, http::HeaderMap, routing::post};
        type Seen = Arc<Mutex<Vec<(String, Value)>>>;
        #[derive(Clone)]
        struct S(Arc<Answer>, Seen);
        async fn h(
            State(s): State<S>,
            h: HeaderMap,
            axum::Json(b): axum::Json<Value>,
        ) -> axum::response::Response {
            use axum::response::IntoResponse;
            assert_eq!(h["authorization"], "Bearer tok");
            let id = b["id"].clone();
            match b["method"].as_str().unwrap() {
                "initialize" => (
                    [("mcp-session-id", "sid-1")],
                    axum::Json(
                        json!({"jsonrpc":"2.0","id":id,"result":{"protocolVersion":MCP_VERSION}}),
                    ),
                )
                    .into_response(),
                "tools/call" => {
                    let name = b["params"]["name"].as_str().unwrap().to_string();
                    assert_eq!(h["mcp-session-id"], "sid-1");
                    let args = b["params"]["arguments"].clone();
                    s.1.lock().unwrap().push((name.clone(), args.clone()));
                    let r = (s.0)(&name, &args);
                    axum::Json(match r {
                        Some(v) if v.get("isError").is_some() => json!({"jsonrpc":"2.0","id":id,"result":v}),
                        Some(v) => json!({"jsonrpc":"2.0","id":id,"result":{"isError":false,"structuredContent":v}}),
                        None => json!({"jsonrpc":"2.0","id":id,"error":{"code":-32602,"message":"Tool not found"}}),
                    })
                    .into_response()
                }
                _ => axum::http::StatusCode::ACCEPTED.into_response(),
            }
        }
        let seen: Seen = Arc::default();
        let app = Router::new()
            .route("/mcp", post(h))
            .with_state(S(Arc::new(answer), seen.clone()));
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", l.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
        (url, seen)
    }

    /// #2193: `found` reads other people's chats and gets no text of them.
    #[tokio::test]
    async fn the_chats_listed_are_not_the_ledgers_and_no_text_is_asked_for() {
        let (url, seen) = serve(|name, args| {
            Some(match name {
                "t3_project_list" => json!({"nextCursor": null,
                    "projects": [{"id": "p", "workspaceRoot": "/repo"}]}),
                "t3_thread_list" => json!({"nextCursor": null, "threads": [
                    {"threadId": "mine", "projectId": "p", "title": "fleet:w"},
                    {"threadId": "a", "projectId": "p", "title": "fix", "status": "running",
                     "providerInstanceId": "claudeAgent", "createdAt": "2026-01-01T00:00:00Z"},
                    {"threadId": "old", "projectId": "p", "title": "gone"},
                    {"threadId": "broken", "projectId": "p", "title": "x"}]}),
                _ => match args["threadId"].as_str()? {
                    "broken" => json!({"isError": true, "content": [{"text": "{}"}]}),
                    "old" => json!({"thread": {"archived": true}}),
                    _ => json!({"thread": {"branch": "b", "worktreePath": null}, "items": []}),
                },
            })
        })
        .await;
        let d = tempfile::tempdir().unwrap();
        let t = t3(d.path(), &url);
        t.ledger.add(entry("k", Life::Reserved)).unwrap();
        t.ledger
            .advance(
                "k",
                Life::Open {
                    thread: "mine".into(),
                },
            )
            .unwrap();
        let got = t.chats().await.unwrap();
        assert_eq!(got.own[0].0, "mine");
        assert_eq!(got.listed.len(), 1, "one unreadable chat hides no other");
        assert!(got.unread[0].starts_with("chat broken not read"), "{got:?}");
        let c = &got.listed[0];
        assert_eq!(c.id, "a");
        // T3 Code's word for the program is turned into the fleet's.
        let program = Program::of(&c.program).unwrap();
        assert_eq!(program.start.t3code, Some("claudeAgent"));
        assert_eq!(
            c.folder.as_deref(),
            Some("/repo"),
            "no worktree: the project's"
        );
        assert_eq!((c.branch.as_deref(), c.status), (Some("b"), "working"));
        for (name, args) in seen.lock().unwrap().iter() {
            match name.as_str() {
                "t3_project_list" | "t3_thread_list" => {}
                "t3_thread_read" => assert_eq!(args["afterPosition"], json!(PAST_THE_ITEMS)),
                other => panic!("{other} called: found only reads"),
            }
        }
    }

    #[tokio::test]
    async fn a_list_whose_cursor_does_not_grow_ends_with_an_error() {
        let page = json!({"nextCursor": 0, "projects": []});
        let (url, _) = stub(vec![("t3_project_list", page)]).await;
        let d = tempfile::tempdir().unwrap();
        let e = t3(d.path(), &url).chats().await.unwrap_err();
        assert!(e.to_string().contains("does not grow"), "{e:#}");
    }

    #[tokio::test]
    async fn the_coordinators_chat_is_launched_in_the_mode_that_asks() {
        let projects = json!({"nextCursor": null,
            "projects": [{"id": "p", "workspaceRoot": "/chat"}]});
        let (url, seen) = stub(vec![
            ("t3_project_list", projects),
            ("t3_thread_launch", json!({"threadId": "mcp:launch:aaa"})),
        ])
        .await;
        let d = tempfile::tempdir().unwrap();
        let settings = Settings {
            url,
            // No file: the token is the one held.
            token_file: d.path().join("none"),
            project: String::new(),
            data_dir: d.path().to_path_buf(),
        };
        let server = T3Code::new(settings, "").unwrap().holding("tok".into());
        server
            .launch_asking(Path::new("/chat"), "coordinator", "m", "first")
            .await
            .unwrap();
        let (tool, args) = seen.lock().unwrap().pop().unwrap();
        assert_eq!(tool, "t3_thread_launch");
        assert_eq!(args["runtimeMode"], "approval-required");
        assert_eq!(args["projectId"], "p");
        assert_eq!(args["message"], "first");
        let none = server
            .launch_asking(Path::new("/other"), "c", "m", "x")
            .await;
        assert!(none.unwrap_err().to_string().contains("no project"));
    }

    #[tokio::test]
    async fn the_chats_project_is_found_through_a_link() {
        let d = tempfile::tempdir().unwrap();
        let (real, link) = (d.path().join("real"), d.path().join("link"));
        std::fs::create_dir(&real).unwrap();
        std::os::unix::fs::symlink(&real, &link).unwrap();
        // T3 Code names the real path, whichever one it was given.
        let root = std::fs::canonicalize(&real).unwrap();
        let projects = json!({"nextCursor": null,
            "projects": [{"id": "p", "workspaceRoot": root}]});
        let (url, seen) = stub(vec![
            ("t3_project_list", projects),
            ("t3_thread_launch", json!({"threadId": "mcp:launch:aaa"})),
        ])
        .await;
        let settings = Settings {
            url,
            token_file: d.path().join("none"),
            project: String::new(),
            data_dir: d.path().to_path_buf(),
        };
        let server = T3Code::new(settings, "").unwrap().holding("tok".into());
        server
            .launch_asking(&link, "coordinator", "m", "first")
            .await
            .unwrap();
        let (_, args) = seen.lock().unwrap().pop().unwrap();
        assert_eq!(args["projectId"], "p");
    }

    fn t3(dir: &Path, url: &str) -> Arc<T3Code> {
        std::fs::write(dir.join("tok"), "tok\n").unwrap();
        Arc::new(
            T3Code::new(
                Settings {
                    url: url.into(),
                    token_file: dir.join("tok"),
                    project: "proj".into(),
                    data_dir: dir.to_path_buf(),
                },
                "inst",
            )
            .unwrap(),
        )
    }

    #[tokio::test]
    async fn a_pane_is_launched_prompted_read_and_closed_only_when_the_ledgers() {
        let d = tempfile::tempdir().unwrap();
        let list: Value = serde_json::from_str(LIST).unwrap();
        let (url, seen) = stub(vec![
            ("t3_thread_launch", json!({"threadId": "mcp:launch:aaa"})),
            ("t3_thread_list", list),
            ("t3_thread_send", json!({"delivery": "started"})),
            ("t3_thread_read", serde_json::from_str(READ).unwrap()),
            (
                "t3_thread_interrupt",
                json!({"status": "interrupt_requested"}),
            ),
            ("t3_thread_organize", json!({"sequence": 4})),
        ])
        .await;
        let m = t3(d.path(), &url);
        let made = m
            .call("workspace.create", json!({"cwd": "/trees/w-1"}))
            .await
            .unwrap();
        let pane = made["root_pane"]["pane_id"].as_str().unwrap().to_string();
        m.call(
            "agent.start",
            json!({"pane_id": pane, "name": "w-1", "kind": "claude", "args": ["--model", "claude-haiku-5-5"]}),
        )
        .await
        .unwrap();
        let launch = seen
            .lock()
            .unwrap()
            .iter()
            .find(|(n, _)| n == "t3_thread_launch")
            .cloned()
            .unwrap()
            .1;
        assert_eq!(launch["title"], "fleet:w-1");
        assert_eq!(launch["clientRequestId"], json!(pane));
        assert_eq!(
            launch["modelSelection"],
            json!({"instanceId": "claudeAgent", "model": "claude-haiku-5-5"})
        );
        assert_eq!(launch["workspaceStrategy"]["worktreePath"], "/trees/w-1");
        // The list holds the person's thread too; the agent list holds only ours.
        let got = m.call("agent.list", json!({})).await.unwrap();
        assert_eq!(got["agents"].as_array().unwrap().len(), 1);
        assert_eq!(got["agents"][0]["name"], "w-1");
        m.call("agent.prompt", json!({"target": "w-1", "text": "hi"}))
            .await
            .unwrap();
        let read = m.call("pane.read", json!({"pane_id": pane})).await.unwrap();
        assert!(
            read["read"]["text"]
                .as_str()
                .unwrap()
                .contains("[assistant] PONG")
        );
        // A thread that is not in the ledger is refused, whatever the server lists.
        for (method, p) in [
            (
                "agent.prompt",
                json!({"target": "thread-persons", "text": "x"}),
            ),
            ("pane.close", json!({"pane_id": "thread-persons"})),
            ("pane.read", json!({"pane_id": "thread-persons"})),
        ] {
            let e = m.call(method, p).await.unwrap_err();
            assert!(format!("{e:#}").contains("pane_refused"), "{method}: {e:#}");
        }
        // Keys: an interrupt is mapped, a letter is not.
        let e = m
            .call("pane.send_keys", json!({"pane_id": pane, "keys": ["a"]}))
            .await
            .unwrap_err();
        assert!(format!("{e:#}").contains("unknown_method"));
        let e = m
            .call("pane.process_info", json!({"pane_id": pane}))
            .await
            .unwrap_err();
        assert!(format!("{e:#}").contains("unknown_method"));
        m.call("pane.close", json!({"pane_id": pane}))
            .await
            .unwrap();
        let names: Vec<String> = seen
            .lock()
            .unwrap()
            .iter()
            .map(|(n, _)| n.clone())
            .collect();
        assert_eq!(
            &names[names.len() - 2..],
            ["t3_thread_interrupt", "t3_thread_organize"]
        );
        for (n, a) in seen.lock().unwrap().iter() {
            if matches!(
                n.as_str(),
                "t3_thread_interrupt" | "t3_thread_organize" | "t3_thread_send"
            ) {
                assert_eq!(
                    a["threadId"], "mcp:launch:aaa",
                    "{n} touched only the ledger's thread"
                );
            }
        }
        assert_eq!(m.ledger.snapshot()[0].life, Life::Closed);
        // Closed: gone.
        let e = m
            .call("pane.close", json!({"pane_id": pane}))
            .await
            .unwrap_err();
        assert!(crate::mux::mux_gone(&e, &["pane_not_found"]));
    }

    fn fail(code: &str) -> Value {
        json!({"isError": true, "content": [{"type": "text",
            "text": json!({"code": code, "message": "m"}).to_string()}]})
    }

    fn opened(m: &T3Code, key: &str, thread: &str) {
        m.ledger.add(entry(key, Life::Reserved)).unwrap();
        m.ledger
            .advance(
                key,
                Life::Open {
                    thread: thread.into(),
                },
            )
            .unwrap();
    }

    fn empty_list() -> Value {
        json!({"nextCursor": null, "threads": []})
    }

    /// The text of the `error` item T3 Code 0.1.17 recorded for a run with Claude signed out.
    pub(crate) const SIGNED_OUT: &str = "Claude could not authenticate. Sign in to Claude Code in this provider's settings, or run `claude auth login` on this environment's machine, then start a new thread. For API-key authentication, check this instance's configured credentials.";

    /// T3 Code as 0.1.17 answered with Claude signed out (fields this reader does not use
    /// dropped): one thread, `idle` until a message is sent, then whatever the returned status
    /// holds, `failed` from the start.
    pub(crate) async fn signed_out(
        dir: &Path,
    ) -> (
        Arc<T3Code>,
        Arc<Mutex<&'static str>>,
        Arc<Mutex<Vec<(String, Value)>>>,
    ) {
        let after = Arc::new(Mutex::new("failed"));
        let status = after.clone();
        let sent = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let (url, seen) = serve(move |name, args| {
            use std::sync::atomic::Ordering::SeqCst;
            let now = if sent.load(SeqCst) { *status.lock().unwrap() } else { "idle" };
            // "unsaid": a finished thread that says nothing of a question.
            let thread = if now == "unsaid" {
                json!({"threadId": "mcp:launch:aaa", "status": "completed", "archived": false})
            } else {
                json!({"threadId": "mcp:launch:aaa", "status": now, "latestRunId": "run:2",
                    "archived": false, "waitingForInput": false})
            };
            let item = |position: u64, run: &str, kind: &str, text: &str| {
                json!({"position": position, "runId": run, "type": kind, "text": text})
            };
            Some(match name {
                "t3_thread_launch" => json!({"threadId": "mcp:launch:aaa"}),
                "t3_thread_list" => json!({"nextCursor": null, "threads": [thread]}),
                "t3_thread_send" => {
                    sent.store(true, SeqCst);
                    json!({"delivery": "started", "status": "starting"})
                }
                // Only the `activity` view holds the `error` item.
                "t3_thread_read" if args["view"] == "activity" => json!({"thread": thread, "items": [
                    item(2, "run:1", "error", "an earlier run's reason"),
                    item(5, "run:2", "assistant_message", "Not logged in · Please run /login"),
                    item(6, "run:2", "error", SIGNED_OUT),
                    item(7, "run:2", "checkpoint", "[]"),
                ]}),
                "t3_thread_read" => json!({"thread": thread, "items": []}),
                "t3_thread_interrupt" => json!({"status": "interrupt_requested"}),
                "t3_thread_organize" => json!({"sequence": 4}),
                "t3_thread_update" => json!({}),
                _ => return None,
            })
        })
        .await;
        (t3(dir, &url), after, seen)
    }

    /// The two answers as T3 Code 0.1.17 gave them: a list entry has `waitingForInput` and no
    /// `pendingRequestCount`, a read the other way round. A thread the list leaves out is known
    /// by its read alone.
    #[tokio::test]
    async fn a_thread_the_list_leaves_out_is_judged_by_its_pending_requests() {
        use crate::mux::Question::{Clear, Open};
        for (status, pending, want) in [("completed", 0, Clear), ("running", 1, Open)] {
            let read = json!({"thread": {"threadId": "mcp:launch:aaa", "status": status,
                "pendingRequestCount": pending, "archived": false}, "items": []});
            let list = json!({"nextCursor": null, "threads": []});
            let (url, _) = stub(vec![("t3_thread_list", list), ("t3_thread_read", read)]).await;
            let d = tempfile::tempdir().unwrap();
            let m = t3(d.path(), &url);
            opened(&m, "k", "mcp:launch:aaa");
            assert_eq!(m.question("k").await, want, "{status} {pending}");
        }
    }

    /// #2173: only a thread that says it has no question open is one to send into.
    #[tokio::test]
    async fn a_question_that_is_open_or_cannot_be_read_counts_as_open() {
        use crate::mux::Question::{Clear, Open, Unread};
        for (waiting, pending, want) in [
            // As 0.1.17 answers: the list has the first, a read the second.
            (json!(false), Value::Null, Clear),
            (Value::Null, json!(0), Clear),
            (Value::Null, json!(1), Open),
            (json!(true), json!(0), Open),
            (json!(false), json!(1), Open),
            (Value::Null, Value::Null, Unread),
        ] {
            let thread = json!({"threadId": "mcp:launch:aaa", "status": "completed",
                "waitingForInput": waiting, "pendingRequestCount": pending});
            let list = json!({"nextCursor": null, "threads": [thread]});
            let (url, _) = stub(vec![("t3_thread_list", list)]).await;
            let d = tempfile::tempdir().unwrap();
            let m = t3(d.path(), &url);
            opened(&m, "k", "mcp:launch:aaa");
            assert_eq!(m.question("k").await, want, "{waiting} {pending}");
            assert_eq!(m.question("other").await, Unread, "not a thread of ours");
        }
    }

    /// A launched thread of `signed_out` in the pane `k`, its first message sent.
    async fn sent_to(m: &Arc<T3Code>) {
        opened(m, "k", "mcp:launch:aaa");
        m.call("agent.prompt", json!({"target": "k", "text": "brief"}))
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn a_failed_run_is_idle_and_says_why() {
        let d = tempfile::tempdir().unwrap();
        let (m, status, _) = signed_out(d.path()).await;
        sent_to(&m).await;
        assert_eq!(
            m.first_run("k").await.unwrap(),
            FirstRun::Failed(SIGNED_OUT.into())
        );
        let got = m.call("agent.get", json!({"target": "k"})).await.unwrap();
        assert_eq!(got["agent"]["agent_status"], "idle");
        let pass = || async { m.run_failures(&[("k".into(), false)]).await.0 };
        assert_eq!(
            pass().await,
            [("k".to_string(), Some(SIGNED_OUT.to_string()))]
        );
        // A ring that waits for the run to be seen is not sent twice over a failed one.
        m.call(
            "agent.prompt",
            json!({"target": "k", "text": "ring", "wait": {"until": ["working", "done"], "timeout_ms": 1}}),
        )
        .await
        .unwrap();
        for ended in ["completed", "interrupted", "cancelled", "rolled_back"] {
            *status.lock().unwrap() = ended;
            assert_eq!(pass().await, [("k".to_string(), None)], "{ended}");
            assert_eq!(
                m.first_run("k").await.unwrap(),
                FirstRun::Started,
                "{ended}"
            );
        }
        // A run still going after the watch is a started agent; none at all is not.
        *status.lock().unwrap() = "running";
        assert_eq!(m.first_run("k").await.unwrap(), FirstRun::Started);
        *status.lock().unwrap() = "idle";
        assert_eq!(m.first_run("k").await.unwrap(), FirstRun::Never);
    }

    #[tokio::test]
    async fn a_pass_over_three_agents_lists_once_and_reads_only_an_unrecorded_failure() {
        let d = tempfile::tempdir().unwrap();
        let (url, seen) = serve(|name, args| {
            let failed = |id: &str| json!({"threadId": id, "status": "failed"});
            Some(match name {
                "t3_thread_list" => json!({"nextCursor": null,
                    "threads": [failed("a"), failed("b"), failed("c")]}),
                // One thread the server refuses to show costs that agent alone.
                "t3_thread_read" if args["threadId"] == "a" => fail("thread_not_found"),
                "t3_thread_read" => json!({"thread": {"latestRunId": "r"}, "items": [
                    {"position": 1, "runId": "r", "type": "error", "text": "why"}]}),
                _ => return None,
            })
        })
        .await;
        let m = t3(d.path(), &url);
        for k in ["a", "b", "c"] {
            opened(&m, k, k);
        }
        let panes = |recorded| ["a", "b", "c"].map(|k| (k.to_string(), recorded));
        let calls = |tool: &str| {
            seen.lock()
                .unwrap()
                .iter()
                .filter(|(n, _)| n == tool)
                .count()
        };
        let (got, ended) = m.run_failures(&panes(false)).await;
        assert!(ended.is_none(), "{ended:?}");
        let why = Some("why".to_string());
        assert_eq!(
            got,
            [("b".to_string(), why.clone()), ("c".to_string(), why)]
        );
        assert_eq!((calls("t3_thread_list"), calls("t3_thread_read")), (1, 3));
        // On record: the list alone.
        assert!(m.run_failures(&panes(true)).await.0.is_empty());
        assert_eq!((calls("t3_thread_list"), calls("t3_thread_read")), (2, 3));
    }

    #[tokio::test]
    async fn a_server_that_does_not_answer_ends_the_pass_after_one_call() {
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", l.local_addr().unwrap());
        let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let taken = calls.clone();
        // Takes every connection and never answers.
        tokio::spawn(async move {
            let mut held = Vec::new();
            while let Ok((s, _)) = l.accept().await {
                taken.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                held.push(s);
            }
        });
        let d = tempfile::tempdir().unwrap();
        let m = t3(d.path(), &url);
        for k in ["a", "b", "c"] {
            opened(&m, k, k);
        }
        let panes = ["a", "b", "c"].map(|k| (k.to_string(), false));
        let (got, ended) = m.run_failures(&panes).await;
        assert!(got.is_empty());
        assert!(ended.unwrap().downcast_ref::<Unanswered>().is_some());
        assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 1);
    }

    #[test]
    fn a_t3code_refusal_has_its_code_parsed() {
        let e = refused("t3_thread_read", "thread_not_found", "gone");
        assert!(crate::mux::mux_gone(&e, &["pane_not_found"]));
        let e = refused("t3_thread_interrupt", "no_active_run", "idle");
        assert!(crate::mux::mux_gone(&e, &["no_active_run"]));
        assert!(!crate::mux::mux_gone(&e, &["pane_not_found"]));
    }

    #[tokio::test]
    async fn an_idle_thread_with_no_run_is_still_archived_on_close() {
        let d = tempfile::tempdir().unwrap();
        let (url, seen) = stub(vec![
            ("t3_thread_interrupt", fail("no_active_run")),
            ("t3_thread_organize", json!({"sequence": 4})),
        ])
        .await;
        let m = t3(d.path(), &url);
        opened(&m, "k", "mcp:launch:aaa");
        m.call("pane.close", json!({"pane_id": "k"})).await.unwrap();
        let names: Vec<String> = seen
            .lock()
            .unwrap()
            .iter()
            .map(|(n, _)| n.clone())
            .collect();
        assert_eq!(names, ["t3_thread_interrupt", "t3_thread_organize"]);
        assert_eq!(m.ledger.snapshot()[0].life, Life::Closed);
    }

    #[tokio::test]
    async fn an_unlisted_thread_is_gone_only_on_proof() {
        let read = |archived: bool| json!({"thread": {"threadId": "mcp:launch:aaa", "status": "completed", "archived": archived}, "items": []});
        // Not listed, but read and not archived (the operator's page, a cursor): the pane stays.
        let d = tempfile::tempdir().unwrap();
        let (url, _) = stub(vec![
            ("t3_thread_list", empty_list()),
            ("t3_thread_read", read(false)),
        ])
        .await;
        let m = t3(d.path(), &url);
        opened(&m, "k", "mcp:launch:aaa");
        let got = m.call("agent.list", json!({})).await.unwrap();
        assert_eq!(got["agents"].as_array().unwrap().len(), 1);
        assert_eq!(got["agents"][0]["agent_status"], "done");
        // Archived: gone.
        let d = tempfile::tempdir().unwrap();
        let (url, _) = stub(vec![
            ("t3_thread_list", empty_list()),
            ("t3_thread_read", read(true)),
        ])
        .await;
        let m = t3(d.path(), &url);
        opened(&m, "k", "mcp:launch:aaa");
        let got = m.call("agent.list", json!({})).await.unwrap();
        assert!(got["agents"].as_array().unwrap().is_empty());
        // Not found: gone.
        let d = tempfile::tempdir().unwrap();
        let (url, _) = stub(vec![
            ("t3_thread_list", empty_list()),
            ("t3_thread_read", fail("thread_not_found")),
        ])
        .await;
        let m = t3(d.path(), &url);
        opened(&m, "k", "mcp:launch:aaa");
        let got = m.call("agent.list", json!({})).await.unwrap();
        assert!(got["agents"].as_array().unwrap().is_empty());
        // The read fails some other way: no proof, the poll fails and the entry is kept.
        let d = tempfile::tempdir().unwrap();
        let (url, _) = stub(vec![
            ("t3_thread_list", empty_list()),
            ("t3_thread_read", fail("internal")),
        ])
        .await;
        let m = t3(d.path(), &url);
        opened(&m, "k", "mcp:launch:aaa");
        assert!(m.call("agent.list", json!({})).await.is_err());
        assert!(matches!(m.ledger.snapshot()[0].life, Life::Open { .. }));
    }

    #[tokio::test]
    async fn a_list_this_reader_cannot_decode_is_an_error_not_an_empty_list() {
        for bad in [
            json!({"nextCursor": null}),
            json!({"threads": [], "nextCursor": "abc"}),
            json!({"threads": [], "nextCursor": 1.5}),
        ] {
            let d = tempfile::tempdir().unwrap();
            let (url, _) = stub(vec![("t3_thread_list", bad)]).await;
            let m = t3(d.path(), &url);
            opened(&m, "k", "mcp:launch:aaa");
            assert!(m.call("agent.list", json!({})).await.is_err());
        }
    }

    #[tokio::test]
    async fn a_lost_launch_is_found_again_and_archived_on_close() {
        let d = tempfile::tempdir().unwrap();
        let (url, seen) = stub(vec![
            ("t3_thread_launch", json!({"threadId": "mcp:launch:zzz"})),
            ("t3_thread_interrupt", fail("no_active_run")),
            ("t3_thread_organize", json!({"sequence": 1})),
        ])
        .await;
        let m = t3(d.path(), &url);
        let mut e = entry("k", Life::Reserved);
        e.launch = Some(json!({"clientRequestId": "k"}));
        m.ledger.add(e).unwrap();
        m.call("pane.close", json!({"pane_id": "k"})).await.unwrap();
        let first = seen.lock().unwrap().clone();
        let seen = first;
        let names: Vec<&str> = seen.iter().map(|(n, _)| n.as_str()).collect();
        assert_eq!(
            names,
            [
                "t3_thread_launch",
                "t3_thread_interrupt",
                "t3_thread_organize"
            ]
        );
        assert_eq!(seen[2].1["threadId"], "mcp:launch:zzz");
        assert_eq!(m.ledger.snapshot()[0].life, Life::Closed);
        // Never launched: nothing is sent.
        let d = tempfile::tempdir().unwrap();
        let (url, seen) = stub(vec![]).await;
        let m = t3(d.path(), &url);
        m.ledger.add(entry("k", Life::Reserved)).unwrap();
        m.call("pane.close", json!({"pane_id": "k"})).await.unwrap();
        assert!(seen.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn a_server_that_refuses_a_launch_leaves_a_reserved_pane_and_nothing_acted() {
        let d = tempfile::tempdir().unwrap();
        let (url, _) = stub(vec![(
            "t3_thread_launch",
            json!({"isError": true, "content": [{"text": r#"{"code":"invalid_request","message":"worktreePath must be one of the project's git worktrees"}"#}]}),
        )])
        .await;
        let m = t3(d.path(), &url);
        let made = m
            .call("workspace.create", json!({"cwd": "/elsewhere"}))
            .await
            .unwrap();
        let pane = made["root_pane"]["pane_id"].as_str().unwrap();
        let e = m
            .call(
                "agent.start",
                json!({"pane_id": pane, "name": "w", "kind": "claude", "args": ["--model", "m"]}),
            )
            .await
            .unwrap_err();
        assert!(e.downcast_ref::<NotTaken>().is_some(), "{e:#}");
        assert_eq!(m.ledger.snapshot()[0].life, Life::Reserved);
    }

    #[tokio::test]
    async fn an_unreachable_server_is_not_taken() {
        let d = tempfile::tempdir().unwrap();
        let m = t3(d.path(), "http://127.0.0.1:1");
        let e = m.call("agent.list", json!({})).await.unwrap_err();
        assert!(e.downcast_ref::<NotTaken>().is_some(), "{e:#}");
    }
}
