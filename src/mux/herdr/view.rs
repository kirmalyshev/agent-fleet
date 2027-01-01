//! herdr behind `mux/view.rs`. Output is `herdr terminal session observe` at the pane's own
//! size, one child per stream; input goes over herdr's socket. `terminal session control` is
//! only the hold of `Fit to this screen`: it resizes the pane even without a size, and herdr's
//! own window shows that.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use anyhow::Context as _;
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, BufReader, Lines};
use tokio::process::{ChildStdin, ChildStdout, Command};

use super::NotReached;
use crate::mux::view::{Broke, DETACHED, Fault, Fit, Held, KILLED, Output, Proof, SILENT};
use crate::mux::{Mux, NotTaken, herdr_call, running_agent};

/// The running herdr sessions on this machine, name to socket.
pub(crate) async fn sessions(herdr: &str) -> Result<BTreeMap<String, PathBuf>, String> {
    let mut cmd = command(herdr);
    cmd.args(["session", "list", "--json"]).kill_on_drop(true);
    let out = tokio::time::timeout(Duration::from_secs(5), cmd.output())
        .await
        .map_err(|_| "herdr did not answer".to_string())?
        .map_err(|e| format!("cannot run herdr on the hub's machine: {e}"))?;
    let v: Value = serde_json::from_slice(&out.stdout)
        .map_err(|_| "herdr did not list its sessions".to_string())?;
    Ok(v["sessions"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|s| s["running"] == true)
        .filter_map(|s| {
            Some((
                s["name"].as_str()?.to_string(),
                PathBuf::from(s["socket_path"].as_str()?),
            ))
        })
        .collect())
}

/// herdr without the pane environment a hub started inside herdr would pass on.
fn command(herdr: &str) -> Command {
    let mut cmd = Command::new(herdr);
    for var in [
        "HERDR_ENV",
        "HERDR_SOCKET_PATH",
        "HERDR_SESSION",
        "HERDR_PANE_ID",
    ] {
        cmd.env_remove(var);
    }
    cmd
}

#[derive(Clone)]
pub(crate) struct View {
    bin: String,
    mux: Mux,
    session: String,
    pane: String,
    /// Scrolled back in herdr when last asked, with each size. Its clones share it: one view's
    /// check, another task's writes.
    back: Arc<AtomicBool>,
    /// herdr kept no row above the screen when last asked, with `back`: a history reads it, and
    /// so waits for no call of its own (#3253, #2879).
    none_above: Arc<AtomicBool>,
    /// herdr's id of the pane's terminal as first seen, shared the same way: a herdr that
    /// restarted may give the pane's name to another program (#2879).
    terminal: Arc<OnceLock<String>>,
}

/// One `observe`: the pipe whose closing ends it, and its lines.
pub(crate) struct Stream {
    _stdin: ChildStdin,
    lines: Lines<BufReader<ChildStdout>>,
}

impl Stream {
    /// Cancel safe.
    pub(crate) async fn next(&mut self) -> Output {
        let Ok(Some(line)) = self.lines.next_line().await else {
            return Output::Gone("herdr ended the stream".into());
        };
        let v: Value = serde_json::from_str(&line).unwrap_or_default();
        if v["type"] == "terminal.closed" {
            return Output::Gone(v["reason"].as_str().unwrap_or("the pane closed").into());
        }
        Output::Frame(line)
    }
}

impl View {
    pub(crate) fn new(bin: &str, sock: &Path, session: &str, pane: &str) -> View {
        View {
            bin: bin.into(),
            mux: Mux::herdr(sock),
            session: session.into(),
            pane: pane.into(),
            back: Arc::default(),
            none_above: Arc::default(),
            terminal: Arc::default(),
        }
    }

    /// `Ok`: whether herdr says that the agent asks something.
    pub(crate) async fn occupied(&self, name: Option<&str>) -> Result<bool, Fault> {
        let got = herdr_call(&self.mux, "agent.get", json!({ "target": self.pane }))
            .await
            .map_err(|e| Fault::of_check(&e, "herdr", "herdr sees no agent in the pane"))?;
        let agent = running_agent(&got).ok_or("the agent left the pane")?;
        if agent["name"].as_str().is_some_and(|n| Some(n) != name) {
            return Err("another agent is in the pane".into());
        }
        if !self.is_same_terminal(agent) {
            return Err("the pane was replaced".into());
        }
        Ok(agent["agent_status"] == "blocked")
    }

    /// While herdr is away the terminal of a new view is not known: each write asks for its own.
    pub(crate) fn is_same(&self, other: &View) -> bool {
        let terminals = self.terminal.get().zip(other.terminal.get());
        self.session == other.session
            && self.pane == other.pane
            && terminals.is_none_or(|(a, b)| a == b)
    }

    /// Whether `of`, an agent's or a pane's answer, names the terminal this view began with. A
    /// herdr that names none leaves it at the other checks.
    fn is_same_terminal(&self, of: &Value) -> bool {
        (of["terminal_id"].as_str())
            .is_none_or(|id| self.terminal.get_or_init(|| id.into()).as_str() == id)
    }

    pub(crate) async fn size(
        &self,
        tty: fn(u32) -> Option<(u16, u16)>,
    ) -> Result<(u16, u16), Fault> {
        let got = herdr_call(
            &self.mux,
            "pane.process_info",
            json!({ "pane_id": self.pane }),
        )
        .await
        .map_err(|e| Fault::of_check(&e, "herdr", "the pane is closed"))?;
        let pid = got["process_info"]["shell_pid"].as_u64();
        // `tty` runs `ps`: not on a worker the other sockets share.
        let read = match pid.and_then(|p| u32::try_from(p).ok()) {
            Some(pid) => tokio::task::spawn_blocking(move || tty(pid)).await.ok(),
            None => None,
        };
        self.ask_scroll().await;
        read.flatten()
            .ok_or_else(|| Fault::new(Proof::Unsure, "the pane's size cannot be read"))
    }

    /// A pane scrolled back in herdr streams its old screen, and what is typed goes to a program
    /// nobody sees (#2500). A herdr that does not say leaves it as it was.
    async fn ask_scroll(&self) {
        let got = herdr_call(&self.mux, "pane.get", json!({ "pane_id": self.pane })).await;
        let Ok(got) = got else { return };
        // Asked as the view opens, so the terminal is known before the first key.
        self.is_same_terminal(&got["pane"]);
        if let Some(n) = got["pane"]["scroll"]["offset_from_bottom"].as_u64() {
            self.back.store(n > 0, Ordering::Relaxed);
        }
        let above = got["pane"]["scroll"]["max_offset_from_bottom"].as_u64();
        self.none_above.store(above == Some(0), Ordering::Relaxed);
    }

    pub(crate) fn scrolled_back(&self) -> bool {
        self.back.load(Ordering::Relaxed)
    }

    /// Before anything is written: back to the newest lines. No call where the pane was last seen
    /// there. A scroll types nothing, so after any failure but a refusal it may be asked again. It
    /// has no longer than a check: the look at the pane was before it.
    async fn bring_down(&self) -> Result<(), Fault> {
        if !self.scrolled_back() {
            return Ok(());
        }
        let params = json!({ "pane_id": self.pane, "offset_from_bottom": 0 });
        let why = "the pane is scrolled back in Herdr, which did not scroll it down";
        tokio::time::timeout(SILENT, herdr_call(&self.mux, "pane.scroll", params))
            .await
            .map_err(|_| Fault::new(Proof::Unsent, why).broke(Broke::NoAnswer))?
            .map_err(|e| {
                let refused = e.is::<NotTaken>() && !e.is::<NotReached>();
                let proof = if refused {
                    Proof::Refused
                } else {
                    Proof::Unsent
                };
                Fault::new(proof, why).broke(Broke::of(&e))
            })?;
        self.back.store(false, Ordering::Relaxed);
        Ok(())
    }

    /// `terminal session <verb>` on the pane, under `wrapper`.
    async fn session(&self, wrapper: &str, verb: &str, (cols, rows): (u16, u16)) -> Option<Held> {
        let (cols, rows) = (cols.to_string(), rows.to_string());
        let args = [
            verb,
            &self.bin,
            "--session",
            &self.session,
            "terminal",
            "session",
            verb,
            &self.pane,
            "--cols",
            &cols,
            "--rows",
            &rows,
        ];
        Held::start(command("sh"), wrapper, &args).await
    }

    /// `observe` ignores a closed stdin, so it runs under `KILLED`.
    pub(crate) async fn stream(&self, size: (u16, u16)) -> Option<Stream> {
        let held = self.session(KILLED, "observe", size).await?;
        Some(Stream {
            _stdin: held.stdin,
            lines: held.stdout.lines(),
        })
    }

    /// `control` itself leaves on a closed stdin, and herdr then gives the pane its size back.
    pub(crate) async fn fit(&self, size: (u16, u16)) -> Option<Fit> {
        self.session(DETACHED, "control", size).await.map(Fit::of)
    }

    /// One write into the pane.
    async fn call(&self, method: &str, params: Value) -> Result<(), Fault> {
        self.bring_down().await?;
        herdr_call(&self.mux, method, params)
            .await
            .map(|_| ())
            .map_err(|e| Fault::of_write(&e, "herdr"))
    }

    pub(crate) async fn text(&self, text: &str) -> Result<(), Fault> {
        let params = json!({ "pane_id": self.pane, "text": text });
        self.call("pane.send_text", params).await
    }

    pub(crate) async fn paste(&self, text: &str) -> Result<(), Fault> {
        let params = json!({ "pane_id": self.pane, "text": text, "keys": [] });
        self.call("pane.send_input", params).await
    }

    pub(crate) async fn key(&self, key: &str) -> Result<(), Fault> {
        let params = json!({ "pane_id": self.pane, "keys": [key] });
        self.call("pane.send_keys", params).await
    }

    /// What the pane shows now, as plain text.
    pub(crate) async fn screen(&self) -> anyhow::Result<String> {
        let params = json!({ "pane_id": self.pane, "source": "visible", "strip_ansi": true });
        let got = herdr_call(&self.mux, "pane.read", params).await?;
        let text = got["read"]["text"].as_str();
        Ok(text.context("herdr gave no screen")?.into())
    }

    /// The last `lines`, and whether herdr keeps none above the screen: a program that draws on
    /// the alternate screen leaves nothing there (#3253). Not told, as by an older herdr: false.
    pub(crate) async fn history(&self, lines: u32) -> Result<(String, bool), String> {
        let params = json!({
            "pane_id": self.pane, "source": "recent", "lines": lines,
            "format": "ansi", "strip_ansi": false,
        });
        match herdr_call(&self.mux, "pane.read", params).await {
            Ok(v) => Ok((
                v["read"]["text"].as_str().unwrap_or_default().into(),
                self.none_above.load(Ordering::Relaxed),
            )),
            Err(_) => Err("herdr could not read the pane".into()),
        }
    }
}
