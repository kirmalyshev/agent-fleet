//! tmux behind the multiplexer port (`mux.rs`): herdr's vocabulary answered through the `tmux`
//! CLI, in herdr's reply shape. The fleet runs its own tmux server per instance
//! (`tmux -L agent-fleet-<instance>`, with no user config: `-f /dev/null`), never the person's
//! default one, and the host's fleet session is a tmux session there. A workspace is a tmux
//! window, marked `@fleet` when the fleet made it (only such a window or its panes is ever
//! closed); a pane is a tmux pane (`%N`), its fleet name the pane option `@fleet_name`.
//!
//! tmux knows no agents: a pane's agent is the shallowest `kill::AGENTS` program in its
//! process tree, its state the screen's verdict (`screen_status`), else `unknown`. tmux pushes
//! no events, so presence is the shared poller's diffs (`mux::feed`), as on Orca. No agent
//! session ids, so no resume. A method with no tmux equivalent fails as `unknown_method`.

use std::collections::{HashMap, VecDeque};
use std::path::Path;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use anyhow::{Context, Result, bail};
use serde_json::{Value, json};
use tokio::sync::watch;

use crate::host::NotTaken;
use crate::mux::{CALL_TIMEOUT, Feed, Pane, Panes, Shot, WAIT_POLL, acted};

/// The names of the tmux server process, `comm` on macOS and Linux: a program under it runs in
/// a tmux pane.
pub const SERVER: [&str; 2] = ["tmux", "tmux: server"];

/// The pane option holding a pane's fleet name; the window option marking a fleet window and
/// the one holding the worktree `worktree.create` made for it.
const OPT_NAME: &str = "@fleet_name";
const OPT_FLEET: &str = "@fleet";
const OPT_WORKTREE: &str = "@fleet_worktree";

const LIST_FMT: &str = "#{pane_id}\t#{window_id}\t#{pane_pid}\t#{pane_current_path}\t#{pane_current_command}\t#{pane_dead}\t#{@fleet_name}";

/// `pane_current_command` of a pane at its shell.
const SHELLS: &[&str] = &["sh", "bash", "zsh", "dash", "ksh", "fish"];

/// A new session's size: tmux gives a detached one 80x24, too small for an agent's screen.
const SIZE: (&str, &str) = ("220", "50");

/// One `list-panes` row of the session.
#[derive(Debug)]
struct Row {
    id: String,
    window: String,
    pid: u32,
    cwd: String,
    command: String,
    dead: bool,
    /// `@fleet_name`: what `agent.start` or `agent.rename` named it.
    name: Option<String>,
}

impl Row {
    fn parse(line: &str) -> Option<Row> {
        let f: Vec<&str> = line.split('\t').collect();
        if f.len() < 7 {
            return None;
        }
        Some(Row {
            id: f[0].to_string(),
            window: f[1].to_string(),
            pid: f[2].parse().ok()?,
            cwd: f[3].to_string(),
            command: f[4].to_string(),
            dead: f[5] == "1",
            name: Some(f[6..].join("\t")).filter(|n| !n.is_empty()),
        })
    }
}

/// The agent program running under `pid`: the shallowest `kill::AGENTS` process in its tree,
/// so an agent's own child program (a codex under claude) is not taken for the pane's agent.
fn agent_in(t: &crate::kill::Table, pid: u32) -> Option<&'static str> {
    let mut children: HashMap<u32, Vec<u32>> = HashMap::new();
    for (&c, p) in t {
        children.entry(p.ppid).or_default().push(c);
    }
    let mut todo = VecDeque::from([pid]);
    let mut seen = std::collections::HashSet::from([pid]);
    while let Some(p) = todo.pop_front() {
        let mut kids = children.get(&p).cloned().unwrap_or_default();
        kids.sort_unstable();
        for c in kids {
            if !seen.insert(c) {
                continue;
            }
            if let Some(&a) = crate::kill::AGENTS.iter().find(|&&a| a == t[&c].name) {
                return Some(a);
            }
            todo.push_back(c);
        }
    }
    None
}

/// What the screen proves of a `kind` agent's state, in herdr's words: the program's own
/// classifier when it has one (`stuck::screen_reader`), a dialog waiting on a person
/// `blocked`, claude's interrupt line `working` and its empty input box `idle`. `unknown`
/// when the screen proves nothing.
fn screen_status(kind: &str, screen: &str) -> &'static str {
    use crate::event::AgentState;
    if let Some(read) = crate::stuck::screen_reader(kind)
        && let Some(s) = read(screen, chrono::Utc::now(), *chrono::Local::now().offset())
    {
        return match s.state {
            AgentState::Idle => "idle",
            AgentState::Working => "working",
            AgentState::Blocked => "blocked",
            AgentState::Done => "done",
            AgentState::Unknown => "unknown",
        };
    }
    if kind != "claude" {
        return "unknown";
    }
    let working = screen
        .lines()
        .zip(crate::stuck::chrome_lines(Some("claude"), screen))
        .any(|(l, chrome)| chrome && l.contains("esc to interrupt"));
    if working {
        "working"
    } else if crate::stuck::dialog_open(screen)
        || crate::spawn::blocking_screen(Some(kind), screen).is_some()
    {
        "blocked"
    } else if crate::spawn::claude_ready(screen) {
        "idle"
    } else {
        "unknown"
    }
}

/// herdr's key name as tmux's; an unknown one is refused before anything is typed.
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

/// A failed `tmux what -t target`: a target tmux cannot find — gone with its window, its
/// session or its whole server — is `NotTaken` and named herdr's way (`pane_not_found`,
/// `workspace_not_found`, `session_not_found`): tmux did nothing. Any other failure may come
/// after tmux acted.
fn refusal(what: &str, target: &str, err: &str) -> anyhow::Error {
    let missing = [
        "can't find pane",
        "can't find window",
        "can't find session",
        "no server running",
        "error connecting to",
    ];
    if !missing.iter().any(|m| err.contains(m)) {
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
    /// The server's name (`tmux -L`).
    socket: String,
    /// The tmux session: the host's fleet session.
    session: String,
    /// The fleet instance its panes' `agent-fleet` talks to (`spawn::pane_identity`).
    pub(crate) instance: String,
    feed: OnceLock<watch::Sender<Shot>>,
}

impl std::fmt::Debug for Tmux {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.describe())
    }
}

impl Tmux {
    /// The fleet `session` of `instance`, on the instance's server `agent-fleet-<instance>`.
    pub fn new(instance: &str, session: &str) -> Self {
        Self {
            socket: format!("agent-fleet-{instance}"),
            session: session.to_string(),
            instance: instance.to_string(),
            feed: OnceLock::new(),
        }
    }

    /// `<server>/<session>`, for the host's start line: `tmux -L <server> attach -t <session>`.
    pub fn describe(&self) -> String {
        format!("{}/{}", self.socket, self.session)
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

    async fn run_in(&self, args: &[&str], stdin: Option<&str>) -> Result<String> {
        use tokio::io::AsyncWriteExt;
        let what = args.first().copied().unwrap_or_default();
        let target = args
            .iter()
            .position(|a| *a == "-t")
            .and_then(|i| args.get(i + 1))
            .copied()
            .unwrap_or_default();
        let mut cmd = tokio::process::Command::new("tmux");
        cmd.args(["-L", &self.socket, "-f", "/dev/null"])
            .args(args)
            .stdin(if stdin.is_some() {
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
        match self
            .run(&["list-panes", "-s", "-t", &self.target(), "-F", LIST_FMT])
            .await
        {
            Ok(out) => Ok(out.lines().filter_map(Row::parse).collect()),
            Err(e) if crate::host::mux_gone(&e, &["session_not_found"]) => Ok(Vec::new()),
            Err(e) => Err(e),
        }
    }

    async fn screen(&self, pane: &str) -> Result<String> {
        self.run(&["capture-pane", "-p", "-t", pane]).await
    }

    /// Each row with its agent and that agent's state.
    async fn panes(&self) -> Result<Vec<(Row, Pane)>> {
        let rows = self.rows().await?;
        let t = tokio::task::spawn_blocking(crate::kill::table)
            .await
            .context("ps")??;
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

    /// `text` as one submission: `send-keys -l` for one line, a bracketed paste for more (a
    /// typed newline would submit mid-text).
    async fn type_text(&self, pane: &str, text: &str) -> Result<()> {
        if text.is_empty() {
            return Ok(());
        }
        if !text.contains('\n') {
            return self
                .run(&["send-keys", "-t", pane, "-l", "--", text])
                .await
                .map(|_| ());
        }
        let buf = format!("agent-fleet-{pane}");
        self.run_in(&["load-buffer", "-b", &buf, "-"], Some(text))
            .await?;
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

    /// A fleet window in `cwd`, as `workspace.create` answers: the session's first window
    /// when there is no session yet.
    async fn window_in(&self, cwd: &str, label: &str) -> Result<Value> {
        let fmt = "#{window_id} #{pane_id}";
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
            Err(e) => return Err(e),
        };
        let made = made.trim();
        let Some((win, pane)) = made.split_once(' ') else {
            bail!("tmux new-window answered {made:?}");
        };
        // From here a window exists: a failure is no longer `NotTaken`.
        self.run(&["set-option", "-w", "-t", win, OPT_FLEET, "1"])
            .await
            .map_err(acted)?;
        Ok(json!({
            "root_pane": { "pane_id": pane },
            "workspace": { "workspace_id": win, "worktree": { "checkout_path": cwd } },
        }))
    }

    /// `worktree.create` with its tree at `<root>/<repo>/<branch, / as ->`, herdr's layout.
    /// git makes the tree first; a window that fails to open takes the tree back with it.
    pub(crate) async fn worktree_create_in(&self, root: &Path, p: &Value) -> Result<Value> {
        let s = |k: &str| p[k].as_str().unwrap_or_default();
        let checkout = Path::new(s("cwd"));
        let repo = checkout
            .file_name()
            .map_or("repo".into(), |r| r.to_string_lossy().into_owned());
        let path = root.join(repo).join(s("branch").replace('/', "-"));
        let tree = path.to_string_lossy().into_owned();
        std::fs::create_dir_all(root).with_context(|| format!("create {}", root.display()))?;
        let base = Some(s("base")).filter(|b| !b.is_empty()).unwrap_or("HEAD");
        crate::spawn::git(
            checkout,
            &["worktree", "add", &tree, "-b", s("branch"), base],
        )
        .await?;
        let tree = crate::scan::real(&tree);
        let opened = self.window_in(&tree, s("label")).await;
        // Only a tree the fleet made here is one `worktree.remove` may remove.
        let marked = match &opened {
            Ok(res) => {
                let win = res["workspace"]["workspace_id"]
                    .as_str()
                    .unwrap_or_default();
                self.run(&["set-option", "-w", "-t", win, OPT_WORKTREE, &tree])
                    .await
                    .map(|_| ())
            }
            Err(_) => Ok(()),
        };
        match opened.and_then(|res| marked.map(|()| res)) {
            Ok(mut res) => {
                res["worktree"] = json!({ "path": tree });
                Ok(res)
            }
            Err(e) => {
                let _ =
                    crate::spawn::git(checkout, &["worktree", "remove", "--force", &tree]).await;
                Err(acted(e))
            }
        }
    }

    /// The worktree of window `win`, when the fleet made it (`@fleet`); one the fleet did not
    /// make is refused, and one the session has not is `workspace_not_found`. From the
    /// session's own list: a `-t` at a gone window is answered with nothing, not an error.
    async fn fleet_window(&self, win: &str) -> Result<String> {
        let fmt = format!("#{{window_id}}\t#{{{OPT_FLEET}}}\t#{{{OPT_WORKTREE}}}");
        let list = match self
            .run(&["list-windows", "-t", &self.target(), "-F", &fmt])
            .await
        {
            Ok(l) => l,
            Err(e) if crate::host::mux_gone(&e, &["session_not_found"]) => String::new(),
            Err(e) => return Err(e),
        };
        let Some(w) = list
            .lines()
            .map(|l| l.splitn(3, '\t').collect::<Vec<_>>())
            .find(|f| f[0] == win)
        else {
            return Err(NotTaken(format!("workspace_not_found: no tmux window {win:?}")).into());
        };
        if w.get(1) != Some(&"1") {
            return Err(NotTaken(format!("pane_refused: {win} is not a fleet window")).into());
        }
        Ok(w.get(2).copied().unwrap_or_default().to_string())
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
                Ok(json!({ "protocol": crate::host::HERDR_PROTOCOL }))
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
                let (r, _) = self.pane(&s("target")).await?;
                self.run(&["set-option", "-p", "-t", &r.id, OPT_NAME, &s("name")])
                    .await?;
                Ok(json!({}))
            }
            "pane.process_info" => {
                let (r, _) = self.pane(&s("pane_id")).await?;
                Ok(json!({ "process_info": { "shell_pid": r.pid } }))
            }
            "workspace.create" => self.window_in(&s("cwd"), &s("label")).await,
            "worktree.create" => {
                let root = crate::scan::herdr_worktrees()
                    .context("no worktree directory (herdr's) for tmux worktrees")?;
                self.worktree_create_in(&root, &p).await
            }
            "pane.send_input" => {
                let pane = s("pane_id");
                // Checked before anything is typed.
                let keys: Vec<String> = p["keys"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .map(|k| key_name(k.as_str().unwrap_or_default()))
                    .collect::<Result<_>>()?;
                self.type_text(&pane, &s("text")).await?;
                if !keys.is_empty() {
                    let mut args = vec!["send-keys", "-t", pane.as_str()];
                    args.extend(keys.iter().map(String::as_str));
                    // Typed: from here a failure is not `NotTaken`.
                    self.run(&args).await.map_err(acted)?;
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
            "pane.read" => Ok(json!({ "read": { "text": self.screen(&s("pane_id")).await? } })),
            "agent.read" => {
                let (r, _) = self.pane(&s("target")).await?;
                Ok(json!({ "read": { "text": self.screen(&r.id).await? } }))
            }
            "agent.start" => {
                let (r, pane) = self.pane(&s("pane_id")).await?;
                if pane.kind.is_some() || !SHELLS.contains(&r.command.as_str()) {
                    return Err(
                        NotTaken(format!("agent_pane_busy: {} runs {}", r.id, r.command)).into(),
                    );
                }
                self.run(&["set-option", "-p", "-t", &r.id, OPT_NAME, &s("name")])
                    .await?;
                let line = std::iter::once(s("kind"))
                    .chain(
                        p["args"]
                            .as_array()
                            .into_iter()
                            .flatten()
                            .filter_map(Value::as_str)
                            .map(str::to_string),
                    )
                    .map(|a| crate::rotate::sh_quote(&a))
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
                let (r, _) = self.pane(&s("target")).await?;
                self.type_text(&r.id, &s("text")).await?;
                // Typed: a failure from here on is not `NotTaken`, or a ring is typed twice.
                self.run(&["send-keys", "-t", &r.id, "Enter"])
                    .await
                    .map_err(acted)?;
                if p["wait"].is_object() {
                    let ms = p["wait"]["timeout_ms"].as_u64().unwrap_or(30_000);
                    self.wait_state(&r.id, &p["wait"]["until"], ms)
                        .await
                        .map_err(acted)?;
                }
                Ok(json!({}))
            }
            "pane.close" => {
                let pane = s("pane_id");
                // The session's own list: `display-message` answers a gone pane with nothing.
                let Some(r) = self.rows().await?.into_iter().find(|r| r.id == pane) else {
                    return Err(NotTaken(format!("pane_not_found: no tmux pane {pane:?}")).into());
                };
                self.fleet_window(&r.window).await?;
                self.run(&["kill-pane", "-t", &pane]).await?;
                Ok(json!({}))
            }
            "workspace.close" => {
                let win = s("workspace_id");
                self.fleet_window(&win).await?;
                self.run(&["kill-window", "-t", &win]).await?;
                Ok(json!({}))
            }
            "worktree.remove" => {
                let win = s("workspace_id");
                let tree = self.fleet_window(&win).await?;
                self.run(&["kill-window", "-t", &win]).await?;
                if tree.is_empty() {
                    bail!("tmux window {win} names no worktree");
                }
                let main = crate::mux::main_checkout(&tree).await.map_err(acted)?;
                let mut args = vec!["worktree", "remove"];
                if p["force"] == json!(true) {
                    args.push("--force");
                }
                args.push(&tree);
                crate::spawn::git(Path::new(&main), &args).await?;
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
    use crate::host::NotTaken;
    use serde_json::json;
    use std::time::Duration;

    #[test]
    fn a_list_panes_line_is_a_row_and_a_short_one_none() {
        let r = Row::parse("%3\t@2\t4242\t/trees/w 1\tzsh\t0\tw-1").unwrap();
        assert_eq!(
            (r.id.as_str(), r.window.as_str(), r.pid, r.cwd.as_str()),
            ("%3", "@2", 4242, "/trees/w 1")
        );
        assert_eq!((r.command.as_str(), r.dead), ("zsh", false));
        assert_eq!(r.name.as_deref(), Some("w-1"));
        let unnamed = Row::parse("%4\t@2\t1\t/\tclaude\t1\t").unwrap();
        assert_eq!(unnamed.name, None, "no @fleet_name: no fleet name");
        assert!(unnamed.dead);
        assert!(Row::parse("%4\t@2\tnot-a-pid\t/\tzsh\t0\t").is_none());
        assert!(Row::parse("%4\t@2").is_none());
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
        // The last pane closed takes the session and then the server with it.
        assert!(gone("%3", "no server running on /tmp/tmux-1/x").contains("pane_not_found"));
        assert!(gone("@2", "can't find window: @2").contains("workspace_not_found"));
        assert!(gone("=s", "can't find session: s").contains("session_not_found"));
        let e = refusal("send-keys", "%3", "lost server");
        assert!(e.downcast_ref::<NotTaken>().is_none(), "{e:#}");
        assert!(!crate::host::mux_gone(&e, &["pane_not_found"]));
    }

    #[test]
    fn the_screen_says_working_idle_blocked_or_nothing() {
        let boxed = "────────────────────\n❯ \n────────────────────\n";
        assert_eq!(screen_status("claude", boxed), "idle");
        let busy = format!("✻ Thinking… (3s · esc to interrupt)\n{boxed}");
        assert_eq!(screen_status("claude", &busy), "working");
        assert_eq!(screen_status("claude", "$ "), "unknown");
        // A program with its own classifier gets its verdict (`stuck::codex_screen`).
        assert_eq!(screen_status("codex", "› \n"), "idle");
        assert_eq!(screen_status("agy", "anything"), "unknown");
    }

    #[test]
    fn the_agent_is_the_shallowest_agent_program_under_the_pane() {
        let t = crate::kill::parse_ps(
            "10 1 zsh\n11 10 claude\n12 11 codex\n20 1 zsh\n21 20 node\n22 21 /x/devin\n30 1 claude\n",
        );
        assert_eq!(agent_in(&t, 10), Some("claude"), "not its codex child");
        assert_eq!(agent_in(&t, 20), Some("devin"));
        assert_eq!(agent_in(&t, 99), None);
        let shell = crate::kill::parse_ps("40 1 zsh\n41 40 sleep\n");
        assert_eq!(agent_in(&shell, 40), None);
    }

    /// A tmux server of the test's own (`-L`, never the default one), killed on drop — on a
    /// panic too — so no run leaves a server behind (#550's review).
    struct Server {
        tmux: std::sync::Arc<Tmux>,
        _dir: tempfile::TempDir,
    }

    impl Server {
        fn start() -> Option<Server> {
            if std::process::Command::new("tmux")
                .arg("-V")
                .output()
                .is_err()
            {
                eprintln!("tmux unavailable: skipped");
                return None;
            }
            let dir = tempfile::tempdir().unwrap();
            let inst = format!("t{}-{}", std::process::id(), rand_suffix());
            Some(Server {
                tmux: std::sync::Arc::new(Tmux::new(&inst, "fleet")),
                _dir: dir,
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

    /// A copy of `sh` named `claude`: `comm` takes its name, so the pane's process tree shows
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
                    "timeout_ms": 5_000 }),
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
                    "timeout_ms": 5_000 }),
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
        assert!(crate::host::running_agent(&got).is_some());
        // A busy pane refuses a second start before typing anything.
        let e = t
            .call(
                "agent.start",
                json!({ "pane_id": pane, "name": "w-2", "kind": "sleep", "args": ["1"], "timeout_ms": 1_000 }),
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
            if crate::host::running_agent(&got).is_none() {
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
        assert!(crate::host::mux_gone(&e, &["pane_not_found"]), "{e:#}");
        let e = t
            .call("workspace.close", json!({ "workspace_id": win }))
            .await
            .unwrap_err();
        assert!(crate::host::mux_gone(&e, &["workspace_not_found"]), "{e:#}");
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
        let root = d.path().join("trees");
        let made = t
            .worktree_create_in(
                &root,
                &json!({ "cwd": repo, "branch": "w/1", "base": "main", "label": "w-1" }),
            )
            .await
            .unwrap();
        let tree = made["worktree"]["path"].as_str().unwrap().to_string();
        assert_eq!(tree, root.join("repo").join("w-1").to_string_lossy());
        assert_eq!(
            made["workspace"]["worktree"]["checkout_path"],
            tree.as_str()
        );
        assert!(git(&repo, &["worktree", "list"]).contains(&tree));
        let ws = made["workspace"]["workspace_id"].as_str().unwrap();
        t.call(
            "worktree.remove",
            json!({ "workspace_id": ws, "force": true }),
        )
        .await
        .unwrap();
        assert!(!std::path::Path::new(&tree).exists(), "the tree is gone");
        assert!(!git(&repo, &["worktree", "list"]).contains(&tree));
        // A branch already taken fails, and leaves no window behind.
        assert!(
            t.worktree_create_in(
                &root,
                &json!({ "cwd": repo, "branch": "w/1", "base": "main", "label": "w-1" }),
            )
            .await
            .is_err()
        );
        assert_eq!(srv.tmux(&["list-windows", "-t", "=fleet"]), "");
    }
}
