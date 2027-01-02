//! The host's side of `agent-fleet restart`: wait for the agent's turn to end, `/exit`, resume
//! the same session in the same pane with the arguments it ran with, and prove it is back. While
//! the pane is the restart's (`Phase::holds_pane`) nothing else types into it and its shell is
//! no news: no `agent.down`, no at-shell report. The shell keeps the environment it exported.

use crate::pane_shell::{not_started, pane_interrupt, program_missing};
use std::collections::HashSet;

use super::*;
use crate::fleet_config::{Profile, host_profile, no_checkout};
use crate::lean::{mcp_with, pane_config};
use crate::program::Program;
use crate::program::start::{BeforeBrief, before_brief, claude_setup, says_late};
use crate::restart::{IDLE_BOUND_MIN, Move, Phase};
use crate::right::Stage;

pub(in crate::host) mod right;

/// The runs not yet answered, so a host that restarts knows which panes were cut off.
const FILE: &str = "restarts.json";

struct Waits {
    idle: Duration,
    exit: Duration,
    shell: Duration,
    proof: Duration,
    /// For herdr to name the session of a program that shows its own resume and its prompt.
    named: Duration,
    poll: Duration,
}

const fn ms(test: u64, real: u64) -> Duration {
    Duration::from_millis(if cfg!(test) { test } else { real })
}

const WAITS: Waits = Waits {
    idle: ms(300, IDLE_BOUND_MIN * 60_000),
    exit: ms(300, 5 * 60_000),
    shell: ms(100, 5 * 60_000),
    proof: ms(300, 3 * 60_000),
    named: ms(30, 10_000),
    poll: ms(5, 1_000),
};

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
struct Run {
    agent: String,
    by: String,
    project: String,
    pane: String,
    #[serde(flatten)]
    phase: Phase,
    /// The command that brings the agent back by hand, once something was typed.
    #[serde(default)]
    recover: String,
    /// Who named the session it came back in.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    proof: Option<Named>,
    /// The host's own, to put a bare program right: no request and no result of it (#2215).
    #[serde(default)]
    right: bool,
}

/// This host's restarts, by request id.
#[derive(Default)]
pub(crate) struct Runs {
    runs: BTreeMap<String, Run>,
    /// The ones a task of this process works on.
    live: HashSet<String>,
    /// Where each agent's recovery is (#2215), kept in [`right::FILE`].
    right: BTreeMap<String, Stage>,
    /// One permit for each recovery between its last proof and its end ([`right::AT_ONCE`]).
    typed: right::Permits,
    /// The bare ones herdr named no session for at the last look.
    unnamed: HashSet<String>,
    /// The panes a start from a record is under way in ([`right::Outcome`]).
    starting: HashSet<String>,
}

/// Who says which session the program came back in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Named {
    Herdr,
    /// The arguments it runs with.
    Arguments,
}

impl Run {
    /// Why it failed, with the way back where there is one.
    fn failure(&self, why: &str) -> String {
        match self.recover.is_empty() {
            true => why.to_string(),
            false => format!("{why}. Recover it with: {}", self.recover),
        }
    }
}

impl Runs {
    pub(super) fn load(dir: &Path) -> Self {
        let file = dir.join(FILE);
        let runs = match std::fs::read_to_string(&file) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Default::default(),
            r => r
                .map_err(anyhow::Error::from)
                .and_then(|t| Ok(serde_json::from_str(&t)?))
                .unwrap_or_else(|e| {
                    eprintln!("agent-fleet host: {}: {e:#}", file.display());
                    Default::default()
                }),
        };
        Self {
            starting: Default::default(),
            runs,
            live: Default::default(),
            right: right::load(dir),
            typed: Default::default(),
            unnamed: Default::default(),
        }
    }

    fn save(&self, dir: &Path) {
        let tmp = dir.join(format!(".{FILE}.tmp"));
        let done = serde_json::to_vec(&self.runs)
            .map_err(anyhow::Error::from)
            .and_then(|b| Ok(std::fs::write(&tmp, b)?))
            .and_then(|()| Ok(std::fs::rename(&tmp, dir.join(FILE))?));
        if let Err(e) = done {
            eprintln!("agent-fleet host: save {FILE}: {e:#}");
        }
    }
}

/// What one restart resumes.
pub(super) struct Plan {
    pub(super) kind: String,
    session: String,
    /// herdr itself named the session, so it will name it again.
    herdr: bool,
    /// The agent's `mcp.json` and its new servers, when some are named (#1271).
    mcp: Option<(PathBuf, serde_json::Map<String, Value>)>,
    /// The fleet's settings file it runs with, whose status line is read afresh (#1502).
    settings: Option<PathBuf>,
    args: Vec<String>,
    cwd: String,
    /// What the program is asked with before its start (`Start::proof`).
    env: BTreeMap<String, String>,
    unset: Vec<String>,
}

/// Why a restart stopped short.
pub(super) enum Stop {
    Refuse(String),
    Fail(String),
    /// The host is draining for a new binary; nothing was typed, so the next one takes it.
    Later,
}

/// A claude whose guard cannot be found is not ended either.
async fn guard_found() -> Result<(), Stop> {
    let found = crate::lean::guard::admitted(None).await;
    found.map_err(|e| Stop::Refuse(format!("{e:#}. Nothing was closed")))
}

/// The guard's entry as it is now, before `/exit`: without it the agent is not ended.
fn settings_afresh(file: &Path) -> Result<(), Stop> {
    let written = crate::lean::refresh_settings(file);
    written.map_err(|e| Stop::Refuse(format!("the guard's entry: {e:#}. Nothing was closed")))
}

fn refuse<T>(why: impl Into<String>) -> Result<T, Stop> {
    Err(Stop::Refuse(why.into()))
}

/// Whether herdr refused a start because `pane` itself still holds the name, as it does for a
/// moment after the session in it exits (#1243). herdr 0.9.5 lists every holder in the message
/// (`candidates: terminal_id=… pane_id=… …`); another pane, or none named, is not this.
pub(super) fn name_held_by(e: &anyhow::Error, pane: &str) -> bool {
    let text = format!("{e:#}");
    let mut holders = text
        .split(" pane_id=")
        .skip(1)
        .map(|h| h.split([' ', ';', '"']).next());
    mux_gone(e, &["agent_name_taken"])
        && holders.next() == Some(Some(pane))
        && holders.all(|h| h == Some(pane))
}

fn resting(agent: &Value) -> bool {
    matches!(agent["agent_status"].as_str(), Some("idle" | "done"))
}

impl Host {
    /// Whether `pane` is a restart's: nothing else types into it, and its shell is no news.
    pub(crate) fn restart_holds(&self, pane: &str) -> bool {
        let r = self.restarts.lock().unwrap();
        r.starting.contains(pane)
            || r.runs
                .values()
                .any(|x| x.pane == pane && x.phase.holds_pane())
    }

    /// Moves a run by its table and writes it down.
    fn restart_move(&self, id: &str, m: Move) -> bool {
        let mut r = self.restarts.lock().unwrap();
        let Some(run) = r.runs.get_mut(id) else {
            return false;
        };
        let Some(next) = run.phase.next(&m) else {
            eprintln!(
                "agent-fleet host: restart {id}: {:?} refused in {:?}",
                m, run.phase
            );
            return false;
        };
        run.phase = next;
        r.save(&self.cfg.data_dir);
        true
    }

    /// Takes up the requests of this host, and answers what a task or an earlier process left.
    pub(crate) async fn restarts_serve(self: &Arc<Self>) {
        let Ok(view) = self.view() else { return };
        // Cut off by a host restart.
        let cut: Vec<(String, Run)> = {
            let r = self.restarts.lock().unwrap();
            r.runs
                .iter()
                .filter(|(id, _)| !r.live.contains(*id))
                .map(|(id, x)| (id.clone(), x.clone()))
                .collect()
        };
        for (id, run) in cut {
            match run.phase {
                Phase::Waiting => {
                    // Nothing was typed: no try of a recovery is spent.
                    if run.right {
                        self.right_move(&run.agent, &crate::right::Move::Refused(id.clone()));
                    }
                    let mut r = self.restarts.lock().unwrap();
                    r.runs.remove(&id);
                    r.save(&self.cfg.data_dir);
                }
                p if p.is_final() => self.restart_answer(&id).await,
                _ => {
                    let why = "the host restarted in the middle of it: look at the pane".into();
                    self.restart_end(&id, Move::Fail(why)).await;
                }
            }
        }
        let prefix = self.agent_id("");
        for (id, ask) in &view.state.restarts {
            if ask.result.is_some() || ask.request.host != self.cfg.host {
                continue;
            }
            // Another session's host on this machine answers its own.
            if !ask.request.agent.starts_with(&prefix) {
                continue;
            }
            {
                let mut r = self.restarts.lock().unwrap();
                if r.runs.contains_key(id) {
                    continue;
                }
                let agent = &ask.request.agent;
                let busy = r.runs.values().any(|x| x.agent == *agent);
                let old = Utc::now() - ask.since > crate::state::REQUEST_MAX_AGE;
                let pane = self.pane_of(agent);
                let phase = match () {
                    _ if old => Some("older than a request may be; ask again"),
                    _ if busy => Some("a restart of it already runs"),
                    _ if pane.is_none() => Some("it is not up in a pane of this host"),
                    _ => None,
                }
                .map_or(Phase::Waiting, |why| Phase::Refused { why: why.into() });
                let start = !phase.is_final();
                let run = Run {
                    agent: agent.clone(),
                    by: ask.by.clone(),
                    project: ask.project.clone(),
                    pane: pane.unwrap_or_default(),
                    phase,
                    recover: String::new(),
                    proof: None,
                    right: false,
                };
                r.runs.insert(id.clone(), run);
                r.live.insert(id.clone());
                r.save(&self.cfg.data_dir);
                if start {
                    tokio::spawn(self.clone().restart_run(id.clone()));
                    continue;
                }
            }
            self.restart_answer(id).await;
            self.restarts.lock().unwrap().live.remove(id);
        }
    }

    async fn restart_run(self: Arc<Self>, id: String) {
        let run = self.restarts.lock().unwrap().runs.get(&id).cloned();
        let Some(run) = run else { return };
        match self.restart_steps(&id, &run.agent, &run.pane).await {
            Ok(()) => self.restart_end(&id, Move::Proved).await,
            Err(Stop::Refuse(why)) => self.restart_end(&id, Move::Refuse(why)).await,
            Err(Stop::Fail(why)) => self.restart_end(&id, Move::Fail(why)).await,
            Err(Stop::Later) => {
                if run.right {
                    self.right_move(&run.agent, &crate::right::Move::Refused(id.clone()));
                }
                let mut r = self.restarts.lock().unwrap();
                r.runs.remove(&id);
                r.save(&self.cfg.data_dir);
            }
        }
        self.restarts.lock().unwrap().live.remove(&id);
        self.wake.notify_one();
    }

    /// The last move of a run, what follows from it, and its answer.
    async fn restart_end(self: &Arc<Self>, id: &str, m: Move) {
        let failed = matches!(m, Move::Fail(_));
        let m = match m {
            Move::Fail(why) => Move::Fail(self.way_back(id, why).await),
            m => m,
        };
        let run = {
            // No doorbell between releasing the pane and taking a lost agent down.
            let _typing = self.typing.lock().await;
            if !self.restart_move(id, m) {
                return;
            }
            let run = self.restarts.lock().unwrap().runs.get(id).cloned();
            let Some(run) = run else { return };
            if failed
                && matches!(
                    crate::rotate::holds_agent(&self.cfg.mux, &run.pane).await,
                    Ok(false)
                )
            {
                self.agent_down(&run.pane, "agent left the pane").await;
            }
            run
        };
        self.restart_answer(id).await;
        if run.right {
            return;
        }
        let name = short(&run.agent);
        let tells: Vec<(String, &str, String)> = match &run.phase {
            Phase::Failed { why } => self
                .at_shell_leads(&run.agent)
                .into_iter()
                .map(|to| {
                    let text = format!("restart of {name} failed: {}", run.failure(why));
                    (to, "BLOCKED", text)
                })
                .collect(),
            // Nothing waits on its own restart: tell it why it did not happen.
            Phase::Refused { why } if run.by == run.agent => vec![(
                run.agent.clone(),
                "INFO",
                format!("you were not restarted: {why}"),
            )],
            _ => Vec::new(),
        };
        for (to, kind, text) in tells {
            let said = crate::cmdline::unlogged(&text);
            eprintln!("agent-fleet host: tells {to} of a restart ({kind}): {said}");
            self.publish(self.presence(Known::MsgSent(MsgSent {
                to,
                kind: kind.into(),
                reference: name.into(),
                text,
                closes: Vec::new(),
                group: None,
                answer_by: None,
            })))
            .await;
        }
    }

    /// `why`, and the run's command to recover kept only where the pane's shell stands alone: it
    /// begins with a line for a shell, which a program there would take as its prompt.
    async fn way_back(&self, id: &str, why: String) -> String {
        let run = self.restarts.lock().unwrap().runs.get(id).cloned();
        let Some(run) = run.filter(|r| !r.recover.is_empty()) else {
            return why;
        };
        let (mux, pane) = (&self.cfg.mux, &run.pane);
        if program_missing(mux, pane).await {
            return why;
        }
        let there = match crate::pane_shell::shell_alone(mux, pane).await {
            Some(false) => "a program runs in",
            _ => "it cannot be told whether a program runs in",
        };
        if let Some(run) = self.restarts.lock().unwrap().runs.get_mut(id) {
            run.recover = String::new();
        }
        format!("{why}; {there} {pane}: look there, and type no command into it")
    }

    /// Writes a finished run's result; kept, and tried again next tick, until it is written.
    async fn restart_answer(&self, id: &str) {
        let run = self.restarts.lock().unwrap().runs.get(id).cloned();
        let Some(run) = run else { return };
        if run.right {
            return self.right_ended(id).await;
        }
        let name = short(&run.agent);
        let (outcome, text) = match &run.phase {
            Phase::Restarted => (
                RestartOutcome::Restarted,
                match run.proof {
                    Some(Named::Arguments) => format!(
                        "{name} restarted in {} with its session, read from the program's own \
                         arguments: herdr has not named it yet",
                        run.pane
                    ),
                    _ => format!("{name} restarted in {} with its session", run.pane),
                },
            ),
            Phase::Refused { why } => (RestartOutcome::Refused, format!("{name}: {why}")),
            Phase::Failed { why } => (
                RestartOutcome::Failed,
                format!("{name}: {}", run.failure(why)),
            ),
            _ => return,
        };
        let body = Known::RestartResult(RestartResult {
            agent: run.agent.clone(),
            outcome,
            text,
        });
        let mut event = self.presence(body).re(id);
        event.project = run.project.clone();
        if self.publish(event).await {
            let mut r = self.restarts.lock().unwrap();
            r.runs.remove(id);
            r.save(&self.cfg.data_dir);
        }
    }

    /// The agent `herdr` sees in `pane`.
    async fn restart_agent(&self, pane: &str) -> Result<Value, Stop> {
        match herdr_call(&self.cfg.mux, "agent.get", json!({ "target": pane })).await {
            Ok(got) if running_agent(&got).is_some() => Ok(got["agent"].clone()),
            Ok(_) => refuse("no program runs in its pane"),
            Err(e) => refuse(format!("herdr cannot say what runs in {pane}: {e:#}")),
        }
    }

    /// The `kind` processes in the pane's foreground with the arguments each was given, the
    /// group's leader first.
    async fn restart_procs(
        &self,
        pane: &str,
        kind: &str,
    ) -> Result<Vec<(Value, Vec<String>)>, Stop> {
        let target = json!({ "pane_id": pane });
        let info = match herdr_call(&self.cfg.mux, "pane.process_info", target).await {
            Ok(v) => v["process_info"].clone(),
            Err(e) => return refuse(format!("its processes cannot be read: {e:#}")),
        };
        Ok(procs_of(&info, kind))
    }

    pub(super) async fn restart_plan(
        &self,
        agent: &str,
        pane: &str,
        mcp: &[String],
    ) -> Result<Plan, Stop> {
        if !self.cfg.mux.is_herdr() {
            return refuse("only herdr says how a program was started");
        }
        // The start comes after `/exit`: a name it would refuse leaves the agent down.
        if let Some(why) = self.cfg.mux.agent_name_problem(short(agent)) {
            return refuse(format!(
                "{why}. Nothing was closed. Rename it first: agent-fleet rename {agent} <new-name>"
            ));
        }
        let got = self.restart_agent(pane).await?;
        let kind = got["agent"].as_str().unwrap_or_default().to_string();
        if Program::of(&kind).is_none_or(|p| p.start.resume.is_none()) {
            return refuse(format!("a {kind} session cannot be resumed"));
        }
        let saved = self.sessions.lock().unwrap().get(agent).cloned();
        let named = got["agent_session"]["value"]
            .as_str()
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        let herdr = named.is_some();
        let session = named
            .or_else(|| {
                let view = self.view().ok().filter(|_| claude_setup(&kind))?;
                crate::rotate::running_session(&view.state, &self.cfg.data_dir, agent, Utc::now())
            })
            .or_else(|| saved.filter(|s| s.kind == kind).map(|s| s.id))
            .filter(|s| !s.is_empty());
        let Some(session) = session else {
            return refuse("no session id is known");
        };
        let procs = self.restart_procs(pane, &kind).await?;
        let Some((proc, args)) = procs.first() else {
            return refuse(format!("herdr does not say how {kind} was started"));
        };
        let cwd = proc["cwd"].as_str().unwrap_or_default().to_string();
        let spawn = self
            .view()
            .ok()
            .and_then(|v| crate::state::find_spawn(&v.state, agent).cloned());
        let tree = spawn.as_ref().and_then(|s| s.result()?.worktree.clone());
        for dir in std::iter::once(&cwd).chain(&tree) {
            if !Path::new(dir).is_dir() {
                return refuse(format!("its directory {dir:?} no longer exists"));
            }
        }
        let request = spawn.as_ref().map(|s| &s.request);
        let wt = tree.as_ref().unwrap_or(&cwd);
        let mcp = match restart_mcp(self, request, wt, args, mcp) {
            Ok(new) => new,
            Err(e) => return refuse(format!("{e:#}")),
        };
        let settings = restart_settings(self, agent, args);
        let Some(args) = crate::program::start::resume_args(&kind, &session, args) else {
            return refuse(format!("a {kind} session cannot be resumed"));
        };
        Ok(Plan {
            kind,
            session,
            herdr,
            mcp,
            settings,
            args,
            cwd,
            // The pane's shell keeps its environment, so the resumed one has the running one's.
            // A test's process is no program's: its PATH would name the machine's own.
            env: (proc["pid"].as_u64().filter(|_| !cfg!(test)))
                .and_then(|p| crate::platform::environ(u32::try_from(p).ok()?))
                .map(|e| variables(&e))
                .unwrap_or_default(),
            unset: Vec::new(),
        })
    }

    /// What the program must say before it is started again, since it may be another version by now,
    /// and the arguments that version needs beside the plan's.
    async fn restart_asked(&self, agent: &str, plan: &Plan) -> Result<Vec<String>, Stop> {
        let Plan {
            kind, args, cwd, ..
        } = plan;
        let bin = crate::tmpdir::bin(agent);
        let program = crate::program::start::found(kind, &plan.env, bin.as_deref());
        let proof = crate::program::Program::of(kind).and_then(|p| p.start.proof);
        let told = match cfg!(test) {
            true => Some(Default::default()),
            false => told_by(&plan.env, proof.map_or(&[], |p| p.env)),
        };
        crate::program::start::proved(kind, program, told, args, cwd, &plan.env, &plan.unset)
            .await
            .map_err(|e| Stop::Refuse(format!("{e:#}. Nothing was closed")))
    }

    /// An empty prompt line for `/exit`. The caller holds the typing lock.
    pub(super) async fn restart_box(&self, pane: &str, kind: &str) -> Result<(), Stop> {
        match crate::stuck::box_to_type(&self.cfg.mux, pane, kind).await {
            Ok(None) => Ok(()),
            Ok(Some(_)) => refuse("its prompt line holds an unsent draft"),
            Err(_) => refuse("its screen cannot be read"),
        }
    }

    /// Why the prompt line or the screen forbids `/exit` now.
    pub(super) async fn restart_screen(&self, pane: &str, kind: &str) -> Result<(), Stop> {
        let params = json!({ "target": pane, "source": "visible", "format": "ansi",
            "strip_ansi": false });
        let got = herdr_call(&self.cfg.mux, "agent.read", params).await;
        let Ok(Some(ansi)) = got.map(|v| v["read"]["text"].as_str().map(str::to_string)) else {
            return refuse("its screen cannot be read");
        };
        match crate::program::screen::typed(kind, &ansi) {
            Some(false) => {}
            Some(true) => return refuse("its prompt line holds an unsent draft"),
            None => return refuse("its prompt line is not on the screen (a dialog?)"),
        }
        let plain = crate::stuck::screen_of(self, pane).await;
        let Some(plain) = plain else {
            return refuse("its screen cannot be read");
        };
        if crate::program::screen::session_list(Some(kind), &plain) {
            return refuse("its pane shows the program's list of sessions");
        }
        if crate::stuck::background_shell(&plain) {
            return refuse("a background shell of it still runs; a restart would stop it");
        }
        Ok(())
    }

    async fn restart_steps(&self, id: &str, agent: &str, pane: &str) -> Result<(), Stop> {
        let right = self.restarts.lock().unwrap().runs.get(id).map(|r| r.right);
        if right == Some(true) {
            return self.right_steps(id, agent, pane).await;
        }
        let (mcp, widen, more) = match self.view() {
            Ok(v) => v.state.restarts.get(id).map(|r| {
                let r = &r.request;
                (r.mcp.clone(), r.widen.clone(), r.more.clone())
            }),
            Err(e) => return refuse(format!("the request cannot be read: {e:#}")),
        }
        .unwrap_or_default();
        // A plain restart would answer a request to widen with a success it is not (#2894).
        if widen.is_some() {
            return refuse("this host does not widen a permission level; nothing was done");
        }
        // Nor one to give or take back what it cannot (#3377).
        if more.is_some() {
            return refuse("this host gives no folder and takes nothing back; nothing was done");
        }
        // What can never work is said at once, not after the wait.
        let plan = self.restart_plan(agent, pane, &mcp).await?;
        self.restart_asked(agent, &plan).await?;
        let deadline = tokio::time::Instant::now() + WAITS.idle;
        let (plan, _busy) = loop {
            let got = self.restart_agent(pane).await?;
            if resting(&got) {
                // Again: the wait may have been long. Before the typing lock, never under it.
                let more = self.restart_asked(agent, &plan).await?;
                if plan.settings.is_some() {
                    guard_found().await?;
                }
                let Some(_typing) = self.typing_lock().await else {
                    return refuse("another program is typing into a pane; nothing was sent");
                };
                // A doorbell may have started a turn meanwhile.
                if resting(&self.restart_agent(pane).await?) {
                    let Some(busy) = self.busy_guard(format!("restart of {agent}")) else {
                        return Err(Stop::Later);
                    };
                    let mut plan = self.restart_plan(agent, pane, &mcp).await?;
                    plan.args.extend(more);
                    self.restart_screen(pane, &plan.kind).await?;
                    self.restart_box(pane, &plan.kind).await?;
                    // Before `/exit`, so a failed write leaves the agent as it is; claude reads
                    // the file only as it starts.
                    if let Some((file, servers)) = &plan.mcp
                        && let Err(e) = crate::lean::write_mcp(file, servers)
                    {
                        return refuse(format!("{e:#}"));
                    }
                    if let Some(file) = &plan.settings {
                        settings_afresh(file)?;
                    }
                    self.restart_exit(id, agent, pane, &plan).await?;
                    break (plan, busy);
                }
            }
            if tokio::time::Instant::now() >= deadline {
                let status = got["agent_status"].as_str().unwrap_or("unknown");
                return refuse(format!(
                    "still {status} after {IDLE_BOUND_MIN} min; not interrupted"
                ));
            }
            tokio::time::sleep(WAITS.poll).await;
        };
        self.restart_left(pane).await?;
        self.restart_move(id, Move::Left);
        crate::rotate::shell_back(&self.cfg.mux, pane, WAITS.shell).await;
        self.restart_move(id, Move::Start);
        self.restart_start(agent, pane, &plan).await?;
        self.restart_move(id, Move::Started);
        let named = self.restart_prove(agent, pane, &plan).await?;
        if let Some(run) = self.restarts.lock().unwrap().runs.get_mut(id) {
            run.proof = Some(named);
        }
        self.program_started(agent);
        self.record_restart(agent, pane).await;
        Ok(())
    }

    /// Records the way back, then sends `/exit`. The caller holds the typing lock.
    async fn restart_exit(
        &self,
        id: &str,
        agent: &str,
        pane: &str,
        plan: &Plan,
    ) -> Result<(), Stop> {
        let quote = crate::cmdline::sh_quote;
        let args: Vec<String> = plan.args.iter().map(|a| quote(a)).collect();
        // herdr starts it where the pane's shell is, so that shell goes there first.
        let recover = format!(
            "herdr pane run {} {} && herdr agent start {} --kind {} --pane {} -- {}",
            quote(pane),
            quote(&format!("cd {}", quote(&plan.cwd))),
            quote(short(agent)),
            quote(&plan.kind),
            quote(pane),
            args.join(" ")
        );
        if let Some(run) = self.restarts.lock().unwrap().runs.get_mut(id) {
            run.recover = recover;
        }
        self.restart_move(id, Move::Exit);
        let params = json!({ "target": pane, "text": "/exit" });
        match herdr_call(&self.cfg.mux, "agent.prompt", params).await {
            Ok(_) => {}
            Err(e) if e.downcast_ref::<NotTaken>().is_some() => {
                return refuse(format!("herdr did not take /exit: {e:#}"));
            }
            // It may have been typed: the wait for the program to leave finds out.
            Err(e) => eprintln!("agent-fleet host: restart {id}: /exit: {e:#}"),
        }
        Ok(())
    }

    async fn restart_left(&self, pane: &str) -> Result<(), Stop> {
        let deadline = tokio::time::Instant::now() + WAITS.exit;
        loop {
            if let Ok(false) = crate::rotate::holds_agent(&self.cfg.mux, pane).await {
                return Ok(());
            }
            let screen = crate::stuck::screen_of(self, pane).await;
            if screen.is_some_and(|s| crate::rotate::exit_dialog(&s)) {
                // Stay: what it runs in the background is not ours to stop.
                let params = json!({ "target": pane, "keys": ["esc"] });
                if let Err(e) = herdr_call(&self.cfg.mux, "agent.send_keys", params).await {
                    return Err(Stop::Fail(format!(
                        "its exit dialog is up and esc failed: {e:#}"
                    )));
                }
                return refuse("it has background work a restart would stop (claude's dialog)");
            }
            if tokio::time::Instant::now() >= deadline {
                return Err(Stop::Fail("it did not leave after /exit".into()));
            }
            tokio::time::sleep(WAITS.poll).await;
        }
    }

    /// The resume typed into the pane, with one new try when the program is not there (#2237).
    async fn restart_start(&self, agent: &str, pane: &str, plan: &Plan) -> Result<(), Stop> {
        let mux = &self.cfg.mux;
        self.restart_typed(agent, pane, plan)
            .await
            .map_err(Stop::Fail)?;
        if !program_missing(mux, pane).await {
            return Ok(());
        }
        pane_interrupt(mux, pane, short(agent))
            .await
            .map_err(|e| Stop::Fail(format!("the resume did not start: {e:#}")))?;
        self.restart_typed(agent, pane, plan)
            .await
            .map_err(Stop::Fail)?;
        if program_missing(mux, pane).await {
            return Err(Stop::Fail(not_started(mux, pane).await));
        }
        Ok(())
    }

    async fn restart_typed(&self, agent: &str, pane: &str, plan: &Plan) -> Result<(), String> {
        let params = json!({
            "name": short(agent),
            "kind": plan.kind,
            "pane_id": pane,
            "args": plan.args,
            "timeout_ms": 120_000,
        });
        let deadline = tokio::time::Instant::now() + WAITS.proof;
        loop {
            let Err(e) = herdr_call(&self.cfg.mux, "agent.start", params.clone()).await else {
                return Ok(());
            };
            // herdr can answer `timeout` while the program is still starting (#411).
            if let Ok(true) = crate::rotate::holds_agent(&self.cfg.mux, pane).await {
                return Ok(());
            }
            let passing = format!("{e:#}").contains("agent_pane_busy") || name_held_by(&e, pane);
            if !passing || tokio::time::Instant::now() >= deadline {
                return Err(format!("the resume did not start: {e:#}"));
            }
            tokio::time::sleep(WAITS.poll).await;
            // It may have come up during the pause: never start it a second time.
            if let Ok(true) = crate::rotate::holds_agent(&self.cfg.mux, pane).await {
                return Ok(());
            }
        }
    }

    /// The program in the pane was started to resume the plan's session: the proof when herdr
    /// names no session. The one before it has left by then.
    async fn resumes(&self, pane: &str, plan: &Plan) -> bool {
        let procs = self.restart_procs(pane, &plan.kind).await;
        procs.is_ok_and(|p| {
            p.first()
                .is_some_and(|(_, a)| a.starts_with(&plan.args[..2]))
        })
    }

    /// [`Self::pane_proof`], and the fleet still has the agent up, so no role, lead, task or keep
    /// was touched.
    async fn restart_prove(&self, agent: &str, pane: &str, plan: &Plan) -> Result<Named, Stop> {
        let named = self.pane_proof(agent, pane, plan).await?;
        if !self
            .view()
            .is_ok_and(|v| v.state.agents.contains_key(agent))
        {
            return Err(Stop::Fail("the fleet no longer has it up".into()));
        }
        Ok(named)
    }

    /// The program is back in the pane, under the agent's name, in the same session, at its
    /// prompt or working. Where herdr named the session before, its word is waited for. Of a program
    /// that tells it only at the next turn (`Start::says_late`) the program's own arguments are the
    /// proof after a while, with its empty prompt line on the screen.
    async fn pane_proof(&self, agent: &str, pane: &str, plan: &Plan) -> Result<Named, Stop> {
        let deadline = tokio::time::Instant::now() + WAITS.proof;
        let by_herdr = plan.herdr && !says_late(&plan.kind);
        let mut shown: Option<tokio::time::Instant> = None;
        let name = short(agent);
        let named = loop {
            // Any other look than the one below begins the time anew.
            let since = shown.take();
            let missing = match self.restart_agent(pane).await {
                Ok(got) => {
                    let session = got["agent_session"]["value"].as_str();
                    let named = match session {
                        Some(_) => Named::Herdr,
                        None => Named::Arguments,
                    };
                    if session.is_some_and(|s| s != plan.session) {
                        return Err(Stop::Fail(format!(
                            "it came back in another session ({})",
                            session.unwrap_or_default()
                        )));
                    }
                    if got["name"].as_str() != Some(name) {
                        let params = json!({ "target": pane, "name": name });
                        if let Err(e) = herdr_call(&self.cfg.mux, "agent.rename", params).await {
                            eprintln!("agent-fleet host: restart: name {pane} {name}: {e:#}");
                        }
                        "under its name"
                    } else if session.is_none() && (by_herdr || !self.resumes(pane, plan).await) {
                        "with a session herdr reports"
                    } else if session.is_none() && plan.herdr {
                        if resting(&got) && self.at_empty_prompt(pane, &plan.kind).await {
                            let first = since.unwrap_or_else(tokio::time::Instant::now);
                            if first.elapsed() >= WAITS.named {
                                break named;
                            }
                            shown = Some(first);
                        }
                        "with a session herdr reports, or at its prompt (a dialog?)"
                    } else if self.at_prompt(pane, &plan.kind, &got).await {
                        break named;
                    } else {
                        "at its prompt (a dialog?)"
                    }
                }
                Err(_) => "in its pane",
            };
            if tokio::time::Instant::now() >= deadline {
                return Err(Stop::Fail(format!("it did not come back {missing}")));
            }
            tokio::time::sleep(WAITS.poll).await;
        };
        Ok(named)
    }

    /// Whether the program in `pane`, `got` by herdr's word, works, or rests with its input box on
    /// the screen where its kind's start waits for one.
    async fn at_prompt(&self, pane: &str, kind: &str, got: &Value) -> bool {
        if got["agent_status"] == "working" {
            return true;
        }
        let screen = crate::stuck::screen_of(self, pane).await;
        resting(got)
            && screen.is_some_and(|s| {
                before_brief(kind) != BeforeBrief::InputBox
                    || crate::program::screen::input_box_shows(kind, &s)
            })
    }

    /// The same of what is in `pane` now. A kind whose start waits for no input box is past
    /// asking; a pane that cannot be read shows none.
    pub(super) async fn prompt_shows(&self, pane: &str, kind: &str) -> bool {
        before_brief(kind) != BeforeBrief::InputBox
            || match self.restart_agent(pane).await {
                Ok(got) => self.at_prompt(pane, kind, &got).await,
                Err(_) => false,
            }
    }

    /// The program's input line is on the screen with nothing in it, and no dialog is: read as
    /// before `/exit`.
    async fn at_empty_prompt(&self, pane: &str, kind: &str) -> bool {
        let params = json!({ "target": pane, "source": "visible", "format": "ansi",
            "strip_ansi": false });
        let got = herdr_call(&self.cfg.mux, "agent.read", params).await;
        let Some(ansi) = got
            .ok()
            .and_then(|v| v["read"]["text"].as_str().map(str::to_string))
        else {
            return false;
        };
        let plain = crate::program::screen::plain(&ansi);
        crate::program::screen::typed(kind, &ansi) == Some(false)
            && crate::program::screen::blocking_screen(Some(kind), &plain).is_none()
    }
}

/// The `kind` processes in the foreground of a pane's `process_info`, with the arguments each
/// was given, the group's leader first.
pub(super) fn procs_of(info: &Value, kind: &str) -> Vec<(Value, Vec<String>)> {
    let mut procs: Vec<(Value, Vec<String>)> = info["foreground_processes"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|p| {
            let argv: Vec<String> = serde_json::from_value(p["argv"].clone()).ok()?;
            let args = crate::restart::program_args(kind, &argv)?.to_vec();
            Some((p.clone(), args))
        })
        .collect();
    procs.sort_by_key(|(p, _)| p["pid"] != info["foreground_process_group_id"]);
    procs
}

/// A process's variables, as `platform::environ` reads them.
fn variables(environ: &[u8]) -> BTreeMap<String, String> {
    let text = String::from_utf8_lossy(environ);
    let pairs = text.split('\0').filter_map(|v| v.split_once('='));
    pairs.map(|(k, v)| (k.into(), v.into())).collect()
}

/// What a program started where `env` is read from gets of `vars`, and none of this process's own.
/// `None`: it could not be read. A Mac leaves a protected program's out and says nothing, so one
/// with neither `HOME` nor `PATH` is no answer.
fn told_by(env: &BTreeMap<String, String>, vars: &[&str]) -> Option<crate::program::start::Told> {
    let read = ["HOME", "PATH"].iter().any(|v| env.contains_key(*v));
    let told = vars.iter().map(|v| (v.to_string(), env.get(*v).cloned()));
    read.then(|| told.collect())
}

/// The fleet's settings file `agent` runs with, by `args`: its scratch's, or the root's lean one.
fn restart_settings(host: &Host, agent: &str, args: &[String]) -> Option<PathBuf> {
    let own = [
        crate::tmpdir::dir(agent),
        host.cfg.config_dir.as_ref().map(|d| d.join("lean")),
    ];
    let own: Vec<PathBuf> = own
        .into_iter()
        .flatten()
        .map(|d| d.join("fleet-settings.json"))
        .collect();
    args.windows(2)
        .filter(|w| w[0] == "--settings")
        .map(|w| PathBuf::from(&w[1]))
        .find(|f| own.contains(f))
}

/// What a restart gives an agent that runs with `args` so that it has the MCP servers its
/// profile and its spawn `r` name now, and the ones `asked` for (#1271): its own `mcp.json` and
/// that file's new servers. `None` with nothing to add. Nothing is written here.
fn restart_mcp(
    host: &Host,
    r: Option<&SpawnRequested>,
    wt: &str,
    args: &[String],
    asked: &[String],
) -> Result<Option<(PathBuf, serde_json::Map<String, Value>)>> {
    let own = r.and_then(|r| {
        let file = crate::tmpdir::dir(&r.agent)?.join("mcp.json");
        let is = |w: &[String]| w[0] == "--mcp-config" && Path::new(&w[1]) == file;
        args.windows(2).any(is).then_some((r, file))
    });
    let Some((r, file)) = own else {
        if asked.is_empty() {
            return Ok(None);
        }
        bail!("mcp: it was not started with an mcp.json of the fleet");
    };
    let load = || -> Result<(PathBuf, Profile)> {
        let checkout = host.cfg.checkouts_now()?.remove(&r.repo);
        let checkout = checkout.ok_or_else(|| no_checkout(&r.repo))?;
        let (_, prof) = host_profile(&checkout, host.cfg.config_dir.as_deref(), r)?;
        Ok((checkout, prof))
    };
    let (checkout, prof) = match load() {
        Ok(found) => found,
        // A restart that asks for no server needs no profile: the agent keeps what it has.
        Err(e) if asked.is_empty() => {
            eprintln!(
                "agent-fleet host: restart of {}: its mcp.json stays: {e:#}",
                r.name
            );
            return Ok(None);
        }
        Err(e) => return Err(e),
    };
    let mut names = prof.mcp.clone();
    names.extend(r.mcp.iter().chain(asked).cloned());
    if names.is_empty() {
        return Ok(None);
    }
    let home = if cfg!(test) {
        crate::tmpdir::base()
    } else {
        crate::tmpdir::home()
    };
    let config = home
        .and_then(|h| pane_config(&prof, &h))
        .ok_or_else(|| anyhow::anyhow!("mcp: no claude config"))?;
    let servers = mcp_with(&file, &config, wt, &checkout, &names)?;
    Ok(Some((file, servers)))
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use serde_json::{Value, json};
    use tokio::io::{AsyncBufReadExt as _, AsyncWriteExt as _, BufReader};
    use tokio::net::{UnixListener, unix::OwnedWriteHalf};

    use super::*;

    const AGENT: &str = "agent:h/s/a";

    /// herdr with one pane `w:1`: a program that `/exit` ends and `agent.start` starts.
    struct Fake {
        /// A seat file is there when the host starts: the coordinator sits in a chat.
        seated: bool,
        /// The chat `mine` was taken in when the host starts.
        chat: bool,
        /// The arguments of the program in a pane other than `w:1`.
        other_args: Vec<String>,
        running: bool,
        kind: String,
        status: String,
        session: Option<String>,
        name: String,
        cwd: String,
        /// The composer's text, ANSI.
        typed: String,
        below: String,
        argv: bool,
        args: Vec<String>,
        /// `agent.get` is never answered; `gets` counts them.
        mute: bool,
        /// The pid the pane's program is listed under.
        pid: u32,
        /// The pid of the pane's shell.
        shell: u32,
        /// A program is there once a line was typed into the shell.
        appears: bool,
        /// The machine's file switches the return after a crash on.
        returns: bool,
        /// Started outside the pane at the first line typed into the shell, naming this.
        survivor: Option<String>,
        survived: Option<std::process::Child>,
        /// The same, started at the first `agent.start`.
        survivor_at_start: Option<String>,
        /// Done at the first `agent.start`: what happens beside a try.
        at_start: Option<Box<dyn FnOnce() + Send>>,
        /// The multiplexer has no pane "w:1" any more.
        pane_gone: bool,
        /// The workspaces closed.
        closed: Vec<String>,
        /// The hub the host writes to; none answers without it.
        hub: Option<String>,
        gets: u32,
        /// `/exit` leaves the program there: with `dialog` it shows claude's exit dialog.
        stays: bool,
        dialog: bool,
        /// herdr cannot read a screen.
        unread: bool,
        start_fails: bool,
        /// This many starts answer `agent_name_taken`, listing `holder` as the panes.
        taken: u32,
        holder: Vec<&'static str>,
        /// After a taken start, the program is up from the second `agent.get` on.
        up_later: bool,
        gets_until_up: u32,
        /// `/exit` is acted on, and its answer never comes.
        exit_unanswered: bool,
        /// herdr refuses `/exit`.
        exit_refused: bool,
        comes_back_as: Option<String>,
        /// herdr names no session after a start.
        unnamed: bool,
        /// What a codex shows once it is started again.
        shows: String,
        /// herdr cannot tell a pane's processes once the program is started again.
        no_info: bool,
        /// What the program runs with after a start, when not what it was given.
        runs_as: Option<Vec<String>>,
        start_ms: u64,
        prompts: Vec<String>,
        /// The lines typed into the pane's shell.
        lines: Vec<String>,
        /// `/exit` ends the program and no shell comes to the front.
        no_shell: bool,
        /// Every pane is one of its own.
        many: Option<Many>,
        starts: Vec<Value>,
        keys: Vec<Value>,
        subs: Vec<std::sync::Arc<tokio::sync::Mutex<OwnedWriteHalf>>>,
    }

    /// Several panes, each with its own program, and how many were between `/exit` and their
    /// proof at once. A started one is unnamed until the host names it, the proof's last step.
    #[derive(Default)]
    struct Many {
        exited: std::collections::BTreeSet<String>,
        started: BTreeMap<String, Value>,
        named: std::collections::BTreeSet<String>,
        between: usize,
        most: usize,
    }

    impl Many {
        fn answer(&mut self, method: &str, p: &Value, cwd: &str) -> Option<Value> {
            let pane = p["target"].as_str().or(p["pane_id"].as_str())?.to_string();
            let running = !self.exited.contains(&pane) || self.started.contains_key(&pane);
            // The fixture's own agent sits in `w:1`; the others are named after their pane.
            let name = match pane.as_str() {
                "w:1" => "a".to_string(),
                p => format!("a{}", p.trim_start_matches("w:")),
            };
            Some(match method {
                "agent.get" => {
                    let unnamed = self.started.contains_key(&pane) && !self.named.contains(&pane);
                    let mut a = json!({ "pane_id": pane, "agent_status": "idle",
                        "name": if unnamed { "" } else { &name } });
                    if running {
                        a["agent"] = "claude".into();
                        a["agent_session"] = json!({ "value": "s1" });
                    }
                    json!({ "agent": a })
                }
                "agent.read" => {
                    let rule = "─".repeat(20);
                    let text = if running {
                        format!("{rule}\n❯ \n{rule}\n")
                    } else {
                        "$ \n".into()
                    };
                    json!({ "read": { "text": text } })
                }
                "pane.process_info" => {
                    let mut argv = vec!["claude".to_string()];
                    match self.started.get(&pane) {
                        Some(s) => argv.extend(args_of(s)),
                        None => argv.extend(["--resume".into(), "s1".into()]),
                    }
                    let procs = match running {
                        true => json!([{ "pid": 7, "argv": argv, "cwd": cwd }]),
                        false => json!([]),
                    };
                    json!({ "process_info": { "shell_pid": 1,
                        "foreground_process_group_id": if running { 7 } else { 1 },
                        "foreground_processes": procs } })
                }
                "agent.prompt" => {
                    self.exited.insert(pane);
                    self.between += 1;
                    self.most = self.most.max(self.between);
                    json!({ "agent": { "agent_status": "working" } })
                }
                "agent.start" => {
                    self.started.insert(pane, p.clone());
                    json!({})
                }
                "agent.rename" => {
                    self.named.insert(pane);
                    self.between -= 1;
                    json!({})
                }
                _ => return None,
            })
        }
    }

    fn args_of(start: &Value) -> Vec<String> {
        serde_json::from_value(start["args"].clone()).unwrap()
    }

    impl Fake {
        fn screen(&self) -> String {
            if self.dialog {
                return "Background work is running\n❯ 1. Exit and stop tasks\n  2. Stay\n\n\
                        Enter to confirm · Esc to cancel\n"
                    .into();
            }
            if !self.running {
                return "$ \n".into();
            }
            if self.kind == "codex" {
                return match self.starts.is_empty() {
                    true => "› \n\n".into(),
                    false => self.shows.clone(),
                };
            }
            let rule = "─".repeat(20);
            format!("{rule}\n❯ {}\n{rule}\n{}\n", self.typed, self.below)
        }

        fn agent(&self) -> Value {
            let mut a = json!({ "name": self.name, "pane_id": "w:1", "agent_status": self.status });
            if self.running {
                a["agent"] = self.kind.clone().into();
            }
            if let Some(s) = &self.session {
                a["agent_session"] = json!({ "value": s });
            }
            a
        }

        fn answer(&mut self, method: &str, p: &Value) -> Result<Value, &'static str> {
            if let Some(many) = &mut self.many
                && let Some(said) = many.answer(method, p, &self.cwd)
            {
                return Ok(said);
            }
            Ok(match method {
                "agent.get" => {
                    if self.gets_until_up > 0 {
                        self.gets_until_up -= 1;
                        self.running |= self.gets_until_up == 0;
                    }
                    json!({ "agent": self.agent() })
                }
                "agent.read" if self.unread => return Err("pane_unreadable"),
                "agent.read" => json!({ "read": { "text": self.screen() } }),
                "pane.process_info" if self.no_info && !self.starts.is_empty() => {
                    return Err("unknown_method");
                }
                "pane.process_info" => {
                    let mut argv = vec![self.kind.clone()];
                    match self.starts.last() {
                        _ if p["pane_id"] != "w:1" => argv.extend(self.other_args.clone()),
                        Some(s) => argv.extend(self.runs_as.clone().unwrap_or_else(|| args_of(s))),
                        None => argv.extend(self.args.iter().cloned()),
                    }
                    let procs = match self.argv && self.running {
                        true => json!([{ "pid": self.pid, "argv": argv, "cwd": self.cwd }]),
                        false => json!([]),
                    };
                    let fg = if self.running || self.no_shell {
                        self.pid
                    } else {
                        self.shell
                    };
                    json!({ "process_info": { "shell_pid": self.shell, "foreground_process_group_id": fg,
                        "foreground_processes": procs } })
                }
                "agent.prompt" if self.exit_refused => return Err("agent_blocked"),
                "agent.prompt" => {
                    let text = p["text"].as_str().unwrap().to_string();
                    if text == "/exit" && !self.stays {
                        self.running = false;
                    } else if text == "/exit" {
                        self.dialog = self.dialog || self.below == "dialog-after-exit";
                    }
                    self.prompts.push(text);
                    json!({ "agent": { "agent_status": "working" } })
                }
                "agent.send_keys" => {
                    self.keys.push(p["keys"].clone());
                    let keys = p["keys"].as_array().into_iter().flatten();
                    for _ in keys.filter(|k| *k == "backspace") {
                        self.typed.pop();
                    }
                    self.dialog = false;
                    json!({})
                }
                "agent.start" => {
                    let name = p["name"].as_str().unwrap_or_default();
                    if crate::state::name_problem(name).is_some() {
                        return Err("invalid_agent_name");
                    }
                    self.starts.push(p.clone());
                    if let Some(beside) = self.at_start.take() {
                        beside();
                    }
                    if let Some(named) = self.survivor_at_start.take() {
                        let mut sh = std::process::Command::new("sh");
                        sh.args(["-c", "sleep 60; :", &named]);
                        self.survived = Some(sh.spawn().unwrap());
                    }
                    if self.start_fails {
                        return Err("no_such_program");
                    }
                    if self.taken > 0 {
                        self.taken -= 1;
                        if self.up_later {
                            self.gets_until_up = 2;
                        }
                        return Err("agent_name_taken");
                    }
                    self.running = true;
                    self.name = p["name"].as_str().unwrap().into();
                    if let Some(s) = &self.comes_back_as {
                        self.session = Some(s.clone());
                    }
                    if self.unnamed {
                        self.session = None;
                    }
                    json!({})
                }
                "agent.rename" => json!({}),
                "pane.send_input" => {
                    self.lines.push(p["text"].as_str().unwrap().to_string());
                    self.running |= self.appears;
                    if let Some(named) = self.survivor.take() {
                        let mut sh = std::process::Command::new("sh");
                        sh.args(["-c", "sleep 60; :", &named]);
                        self.survived = Some(sh.spawn().unwrap());
                    }
                    json!({})
                }
                "pane.send_keys" | "pane.wait_for_output" => json!({}),
                "pane.get" if self.pane_gone => return Err("pane_not_found"),
                "pane.get" => json!({}),
                // The workspace of the folder is open already, and `create` answers with it.
                "workspace.list" => json!({ "workspaces": [{ "workspace_id": "w9" }] }),
                "workspace.create" => json!({
                    "workspace": { "workspace_id": "w9" }, "root_pane": { "pane_id": "w9:1" },
                }),
                "workspace.close" => {
                    let id = p["workspace_id"].as_str().unwrap_or_default();
                    self.closed.push(id.to_string());
                    json!({})
                }
                "agent.list" => json!({ "agents": [self.agent()] }),
                // Refused, not silence: a new call of the host fails its test at once.
                _ => return Err("unknown_method"),
            })
        }

        fn message(&self) -> String {
            let holders: Vec<String> = self
                .holder
                .iter()
                .map(|p| format!("terminal_id=t pane_id={p} workspace_id=w status=Idle"))
                .collect();
            format!(
                "agent name a is already used; candidates: {}",
                holders.join("; ")
            )
        }
    }

    struct Fx {
        host: Arc<Host>,
        fake: Arc<Mutex<Fake>>,
        _dir: tempfile::TempDir,
    }

    async fn serve(fake: Arc<Mutex<Fake>>, listener: UnixListener) {
        loop {
            let (s, _) = listener.accept().await.unwrap();
            let fake = fake.clone();
            tokio::spawn(async move {
                let (rd, mut wr) = s.into_split();
                let Ok(Some(line)) = BufReader::new(rd).lines().next_line().await else {
                    return;
                };
                let req: Value = serde_json::from_str(&line).unwrap();
                let method = req["method"].as_str().unwrap().to_string();
                if method == "events.subscribe" {
                    let ok = json!({ "id": "fleet", "result": { "type": "subscription_started" } });
                    wr.write_all(format!("{ok}\n").as_bytes()).await.unwrap();
                    let wr = Arc::new(tokio::sync::Mutex::new(wr));
                    fake.lock().unwrap().subs.push(wr);
                    return;
                }
                let start_ms = fake.lock().unwrap().start_ms;
                if method == "agent.start" {
                    tokio::time::sleep(Duration::from_millis(start_ms)).await;
                }
                if method == "agent.get" {
                    let mut f = fake.lock().unwrap();
                    f.gets += 1;
                    if f.mute {
                        return;
                    }
                }
                let answer = fake.lock().unwrap().answer(&method, &req["params"]);
                let reply = match answer {
                    Ok(result) => json!({ "id": "fleet", "result": result }),
                    Err(code) => {
                        let message = fake.lock().unwrap().message();
                        json!({ "id": "fleet", "error": { "code": code, "message": message } })
                    }
                };
                // The watcher hears the program leave.
                if method == "agent.prompt" && !fake.lock().unwrap().running {
                    let ev = json!({ "event": "pane.agent_status_changed",
                        "data": { "pane_id": "w:1", "agent": null } });
                    let subs = fake.lock().unwrap().subs.clone();
                    for s in subs {
                        let _ = s.lock().await.write_all(format!("{ev}\n").as_bytes()).await;
                    }
                }
                if method == "agent.prompt" && fake.lock().unwrap().exit_unanswered {
                    return;
                }
                wr.write_all(format!("{reply}\n").as_bytes()).await.unwrap();
            });
        }
    }

    /// A host on the fake, `a` up in `w:1` in session `s1`, its watcher running.
    async fn fx(change: impl FnOnce(&mut Fake)) -> Fx {
        fx_in(change, Default::default()).await
    }

    async fn fx_in(change: impl FnOnce(&mut Fake), checkouts: BTreeMap<String, PathBuf>) -> Fx {
        let dir = tempfile::tempdir().unwrap();
        let sock = dir.path().join("herdr.sock");
        let mut fake = Fake {
            seated: false,
            chat: false,
            other_args: Vec::new(),
            running: true,
            kind: "claude".into(),
            status: "idle".into(),
            session: Some("s1".into()),
            name: "a".into(),
            cwd: dir.path().to_string_lossy().into_owned(),
            typed: "\x1b[2mtry this\x1b[0m".into(),
            below: String::new(),
            argv: true,
            args: ["--model", "opus", "--resume", "old", "--", "go"]
                .map(String::from)
                .into(),
            mute: false,
            pid: 7,
            shell: 1,
            appears: false,
            returns: false,
            survivor: None,
            survived: None,
            survivor_at_start: None,
            at_start: None,
            hub: None,
            pane_gone: false,
            closed: Vec::new(),
            gets: 0,
            stays: false,
            dialog: false,
            unread: false,
            start_fails: false,
            taken: 0,
            holder: vec!["w:1"],
            up_later: false,
            gets_until_up: 0,
            exit_unanswered: false,
            exit_refused: false,
            comes_back_as: None,
            unnamed: false,
            shows: "› \n\n".into(),
            runs_as: None,
            no_info: false,
            start_ms: 0,
            prompts: Vec::new(),
            lines: Vec::new(),
            no_shell: false,
            many: None,
            starts: Vec::new(),
            keys: Vec::new(),
            subs: Vec::new(),
        };
        change(&mut fake);
        if fake.seated {
            let seat = json!({"version": 1, "attempt": "a", "state": "seated", "session": "s",
                "program": "claude", "url": "http://127.0.0.1:1", "token_file": "/none",
                "thread": "mcp:chat"});
            std::fs::write(crate::seat::path(dir.path()), seat.to_string()).unwrap();
        }
        if fake.chat {
            let chats = json!({"version": 1, "chats": [{"name": "mine", "session": "s",
                "program": "claude", "url": "http://127.0.0.1:1", "token_file": "/none",
                "thread": "mcp:mine"}]});
            let file = dir.path().join("taken-chats.json");
            std::fs::write(file, chats.to_string()).unwrap();
        }
        let info = fake.agent();
        let fake = Arc::new(Mutex::new(fake));
        tokio::spawn(serve(fake.clone(), UnixListener::bind(&sock).unwrap()));
        let cfg = Config {
            host: "h".into(),
            session: "s".into(),
            mux: crate::mux::Mux::herdr(sock).with_seat(dir.path(), "s", "i"),
            replica: dir.path().join("replica.db"),
            data_dir: dir.path().to_path_buf(),
            repos: Vec::new(),
            checkouts,
            config_dir: fake.lock().unwrap().returns.then(|| {
                let file = dir.path().join("fleet.toml");
                std::fs::write(file, "[comeback]\nstart = true\n").unwrap();
                dir.path().to_path_buf()
            }),
            locks: Vec::new(),
            heavy_root: None,
            lower: false,
            stall_min: 15,
            waiting_min: 10,
            stuck_act: false,
            scratch: None,
        };
        let hub = fake.lock().unwrap().hub.clone();
        let client = Client::new(
            hub.as_deref().unwrap_or("http://127.0.0.1:1"),
            "t".into(),
            dir.path().join("spool.jsonl"),
        );
        let store = Store::open(&dir.path().join("replica.db")).unwrap();
        let host = Arc::new(Host::new(cfg, client, store));
        let returns = fake.lock().unwrap().returns;
        let epoch = host.agent_up("w:1", &info).await;
        // After a crash of the server no watch books the agent as ended: there is none.
        if !returns {
            host.watch_pane("w:1".into(), epoch);
        }
        Fx {
            host,
            fake,
            _dir: dir,
        }
    }

    impl Fx {
        fn append(&self, event: crate::event::Event) {
            self.host.replica.lock().unwrap().append(&event).unwrap();
        }

        fn ask(&self) -> String {
            self.ask_mcp(&[])
        }

        fn ask_mcp(&self, mcp: &[&str]) -> String {
            self.ask_of(AGENT, mcp)
        }

        fn ask_of(&self, agent: &str, mcp: &[&str]) -> String {
            let by = Actor {
                kind: ActorKind::Host,
                id: "host:h".into(),
            };
            let body = Known::RestartRequested(RestartRequested {
                widen: None,
                more: None,
                agent: agent.into(),
                host: "h".into(),
                mcp: mcp.iter().map(|n| n.to_string()).collect(),
            });
            let e = Envelope::new(by, "p", body).into_event();
            let id = e.id.clone();
            self.append(e);
            id
        }

        async fn answer(&self, id: &str) -> RestartResult {
            for _ in 0..600 {
                let view = self.host.view().unwrap();
                if let Some(r) = view.state.restarts[id].result.clone() {
                    return r;
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            panic!("no restart.result");
        }

        async fn restart(&self) -> RestartResult {
            let id = self.ask();
            self.host.restarts_serve().await;
            self.answer(&id).await
        }

        fn events(&self) -> Vec<Known> {
            let all = self.host.replica.lock().unwrap().all().unwrap();
            all.into_iter()
                .filter_map(|e| match e.body {
                    Body::Known(k) => Some(k),
                    Body::Unknown(_) => None,
                })
                .collect()
        }

        fn told(&self, kind: &str) -> Vec<MsgSent> {
            self.events()
                .into_iter()
                .filter_map(|k| match k {
                    Known::MsgSent(m) if m.kind == kind => Some(m),
                    _ => None,
                })
                .collect()
        }

        fn downs(&self) -> usize {
            let down = |k: &Known| matches!(k, Known::AgentDown(_));
            self.events().iter().filter(|k| down(k)).count()
        }
    }

    fn settings_args() -> Vec<String> {
        let file = crate::tmpdir::dir(AGENT)
            .unwrap()
            .join("fleet-settings.json");
        let file = file.to_string_lossy();
        ["--model", "opus", "--settings", &file, "--resume", "old"]
            .map(String::from)
            .into()
    }

    /// The log says this host spawned `a` into `pane`.
    fn spawned_into(f: &Fx, pane: &str) {
        let by = || Actor {
            kind: ActorKind::Host,
            id: "host:h".into(),
        };
        let request: SpawnRequested = serde_json::from_value(json!({
            "name": "a", "agent": AGENT, "host": "h", "session": "s", "repo": "o/r",
            "branch": "b", "profile": "p", "brief": "x", "why": "t"
        }))
        .unwrap();
        let asked = Envelope::new(by(), "p", Known::SpawnRequested(Box::new(request)));
        let id = asked.id.clone();
        f.append(asked.into_event());
        let answer = crate::event::SpawnResult {
            agent: AGENT.into(),
            ok: true,
            pane: Some(pane.into()),
            worktree: None,
            error: None,
            branch: None,
            model: None,
        };
        let mut answered = Envelope::new(by(), "p", Known::SpawnResult(answer));
        answered.re = Some(id);
        f.append(answered.into_event());
    }

    /// A spawned `a` with its record, back up without the fleet's settings: what a
    /// multiplexer's own resume leaves. Its profile is in `repo`.
    async fn bare(change: impl FnOnce(&mut Fake)) -> (Fx, tempfile::TempDir) {
        let repo = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(repo.path().join(".agent-fleet")).unwrap();
        std::fs::write(
            repo.path().join(".agent-fleet/fleet.toml"),
            "brief = \"b.md\"\n[profiles.p]\nkind = \"claude\"\nargs = [\"--verbose\"]\n\
             env = { FOO = \"bar\" }\n[[rules]]\nprofile = \"p\"\n",
        )
        .unwrap();
        let checkouts = [("o/r".to_string(), repo.path().to_path_buf())].into();
        let f = fx_in(
            |f| {
                f.args = ["--resume", "s1"].map(String::from).into();
                change(f);
            },
            checkouts,
        )
        .await;
        spawned_into(&f, "w:1");
        let settings = crate::tmpdir::dir(AGENT)
            .unwrap()
            .join("fleet-settings.json");
        std::fs::create_dir_all(settings.parent().unwrap()).unwrap();
        std::fs::write(&settings, "{}").unwrap();
        let folder = f.fake.lock().unwrap().cwd.clone();
        let record = crate::starts::Record {
            agent: AGENT.into(),
            kind: "claude".into(),
            args: Some(vec!["--settings".into(), settings.to_string_lossy().into()]),
            model: Some("opus".into()),
            folder,
            mux: "herdr".into(),
            source: crate::starts::Source::Profile {
                profile: "p".into(),
                repo: "o/r".into(),
            },
            origin: crate::starts::Origin::Fleet,
            fleet_session: Some("s1".into()),
            ..Default::default()
        };
        crate::starts::save(&f.host.cfg.data_dir, &record);
        (f, repo)
    }

    /// Passes of the scan until no run is left.
    async fn passes(f: &Fx, looked: &mut crate::host::starts::Looked, n: usize) {
        for _ in 0..n {
            f.host.keep_starts(looked).await;
            for _ in 0..600 {
                if f.host.restarts.lock().unwrap().runs.is_empty() {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        }
    }

    fn stage(f: &Fx) -> Option<crate::right::Stage> {
        f.host.restarts.lock().unwrap().right.get(AGENT).cloned()
    }

    #[tokio::test]
    async fn a_bare_agent_is_started_again_with_its_variables_and_arguments_and_told_once() {
        let (f, _repo) = bare(|_| {}).await;
        passes(&f, &mut Default::default(), 2).await;
        let fake = f.fake.lock().unwrap();
        assert_eq!(fake.prompts, ["/exit"]);
        assert_eq!(fake.starts.len(), 1);
        let args = args_of(&fake.starts[0]);
        assert_eq!(&args[..3], ["--resume", "s1", "--verbose"]);
        assert!(
            args.ends_with(&["--model".into(), "opus".into()]),
            "{args:?}"
        );
        assert!(args.contains(&"--settings".into()), "{args:?}");
        assert!(
            fake.lines.iter().any(|l| l.contains("FOO=bar")),
            "{:?}",
            fake.lines
        );
        drop(fake);
        assert_eq!(stage(&f), None);
        let info = f.told("INFO");
        assert_eq!(info.len(), 1, "{info:?}");
        assert_eq!(info[0].to, AGENT);
        assert!(f.told("BLOCKED").is_empty());
        // Held all along: never reported as gone, so no task of it was released.
        let down = |k: &Known| matches!(k, Known::AgentDown(_));
        assert!(!f.events().iter().any(down));
    }

    /// A shell in `w:1` that stands in the folder of the record of `a`.
    async fn ended(
        change: impl FnOnce(&mut Fake),
    ) -> (Fx, tempfile::TempDir, crate::starts::Record) {
        let (f, repo) = bare(|f| {
            f.running = false;
            // This process stands for the shell: its real folder is what is asked.
            f.shell = std::process::id();
            change(f);
        })
        .await;
        let read = crate::starts::read(&f.host.cfg.data_dir, AGENT);
        let crate::starts::Read::Found(mut record) = read else {
            panic!("{read:?}");
        };
        let here = std::env::current_dir().unwrap();
        record.folder = here.to_string_lossy().into_owned();
        (f, repo, *record)
    }

    /// The id of an agent in a pane herdr has no name for: the pane's.
    const UNNAMED: &str = "agent:h/s/w:1";

    #[tokio::test]
    async fn a_restart_of_an_agent_herdr_would_not_start_again_closes_nothing() {
        let f = fx(|f| f.name = String::new()).await;
        let id = f.ask_of(UNNAMED, &[]);
        f.host.restarts_serve().await;
        let got = f.answer(&id).await;
        assert_eq!(got.outcome, RestartOutcome::Refused, "{}", got.text);
        let rename = format!("agent-fleet rename {UNNAMED} <new-name>");
        assert!(got.text.contains(&rename), "{}", got.text);
        let fake = f.fake.lock().unwrap();
        assert!(fake.running);
        assert!(fake.prompts.is_empty() && fake.starts.is_empty());
    }

    #[tokio::test]
    async fn one_with_such_a_name_is_not_returned_and_its_lead_gets_the_way_by_hand() {
        let (f, _repo, session) = listed(|_| {}, json!({})).await;
        let data = &f.host.cfg.data_dir;
        let crate::starts::Read::Found(mut record) = crate::starts::read(data, AGENT) else {
            panic!("no record");
        };
        record.agent = UNNAMED.into();
        crate::starts::save(data, &record);
        let up = Known::AgentUp(AgentUp {
            agent: UNNAMED.into(),
            host: "h".into(),
            kind: Some("claude".into()),
            state: AgentState::Idle,
            pane: Some("w:1".into()),
        });
        let by = Actor {
            kind: ActorKind::Host,
            id: "host:h".into(),
        };
        f.append(Envelope::new(by, "p", up).into_event());
        let mut list = on_list(&f);
        let entry = list["agents"][AGENT].take();
        list["at"] = json!(chrono::Utc::now() - chrono::Duration::hours(1));
        list["agents"] = json!({ UNNAMED: entry });
        // The crash left its old pane to a shell; `w:1` is where it is resumed by hand.
        list["agents"][UNNAMED]["pane"] = json!("w:9");
        std::fs::write(data.join("return.json"), list.to_string()).unwrap();

        step(&f).await;
        step(&f).await;

        let e = on_list(&f)["agents"][UNNAMED].clone();
        assert_eq!(e["state"]["name"], "held", "{e}");
        let why = e["state"]["why"].as_str().unwrap();
        for part in [
            "herdr wants",
            record.folder.as_str(),
            "claude --resume",
            &session,
            "--settings",
            "agent-fleet adopt <pane> <new-name>",
            "role and tasks stay with agent:h/s/w:1",
        ] {
            assert!(why.contains(part), "{part}: {why}");
        }
        let state = f.host.view().unwrap().state.clone();
        let mut cannot = Default::default();
        f.host.comeback_unreturned(&state, &mut cannot).await;
        assert!(cannot[UNNAMED].ends_with(why), "{cannot:?}");
        // It does not end by itself, so nobody is told to wait for the host.
        assert!(
            why.contains("By hand") && !why.contains("by itself"),
            "{why}"
        );
        // The same asked of a start itself, as of one that runs bare.
        let got = f.host.start_recorded(&record, "w:1", || true).await;
        assert!(
            matches!(&got, super::right::Outcome::NotTyped(w) if w.contains("herdr wants")),
            "{got:?}"
        );
        // Resumed by hand in another pane, under a new name: the old entry ends by itself.
        f.fake.lock().unwrap().running = true;
        f.host.comeback_due(chrono::Utc::now()).await;
        let e = on_list(&f)["agents"][UNNAMED].clone();
        assert_eq!(e["state"]["name"], "back", "{e}");
        let fake = f.fake.lock().unwrap();
        assert!(fake.starts.is_empty() && fake.lines.is_empty());
    }

    #[tokio::test]
    async fn a_start_from_a_record_types_the_session_into_the_shell_and_holds_its_pane() {
        let (f, _repo, record) = ended(|_| {}).await;
        let mut held = false;
        let about = || {
            held = f.host.restart_holds("w:1");
            true
        };
        let got = f.host.start_recorded(&record, "w:1", about).await;
        assert_eq!(got, right::Outcome::Up);
        assert!(held && !f.host.restart_holds("w:1"));
        let fake = f.fake.lock().unwrap();
        assert_eq!(fake.starts.len(), 1);
        assert_eq!(
            &args_of(&fake.starts[0])[..3],
            ["--resume", "s1", "--verbose"]
        );
        assert!(
            fake.lines.iter().any(|l| l.contains("FOO=bar")),
            "{:?}",
            fake.lines
        );
        // No `/exit`: there was no program.
        assert!(fake.prompts.is_empty());
    }

    #[tokio::test]
    async fn a_start_from_a_record_types_nothing_into_a_program_or_unasked() {
        use right::Outcome::NotTyped;
        let (f, _repo, record) = ended(|f| f.running = true).await;
        let got = f.host.start_recorded(&record, "w:1", || true).await;
        assert!(
            matches!(&got, NotTyped(why) if why.contains("no shell alone")),
            "{got:?}"
        );
        assert!(f.fake.lock().unwrap().lines.is_empty());

        let (f, _repo, record) = ended(|_| {}).await;
        let got = f.host.start_recorded(&record, "w:1", || false).await;
        assert!(matches!(got, NotTyped(_)), "{got:?}");
        let unproved = crate::starts::Record {
            fleet_session: None,
            ..record
        };
        let got = f.host.start_recorded(&unproved, "w:1", || true).await;
        assert!(matches!(got, NotTyped(_)), "{got:?}");
        assert!(f.fake.lock().unwrap().starts.is_empty());
        assert!(!f.host.restart_holds("w:1"));
    }

    #[tokio::test]
    async fn a_start_from_a_record_types_nothing_from_another_folder_or_beside_a_program() {
        use right::Outcome::NotTyped;
        let (f, repo, record) = ended(|_| {}).await;
        for (folder, why) in [
            (
                repo.path().to_string_lossy().into_owned(),
                "not in its folder",
            ),
            (
                repo.path().join("gone").to_string_lossy().into_owned(),
                "is gone",
            ),
        ] {
            let elsewhere = crate::starts::Record {
                folder,
                ..record.clone()
            };
            let got = f.host.start_recorded(&elsewhere, "w:1", || true).await;
            assert!(
                matches!(&got, NotTyped(said) if said.contains(why)),
                "{got:?}"
            );
        }
        assert!(f.fake.lock().unwrap().lines.is_empty());

        // The multiplexer or a person starts it while the shell is set up.
        let (f, _repo, record) = ended(|f| f.appears = true).await;
        let mut asked = false;
        let about = || {
            asked = true;
            true
        };
        let got = f.host.start_recorded(&record, "w:1", about).await;
        assert!(
            matches!(&got, NotTyped(why) if why.contains("no shell alone")),
            "{got:?}"
        );
        assert!(!asked && f.fake.lock().unwrap().starts.is_empty());
    }

    #[tokio::test]
    async fn a_start_dropped_half_way_lets_go_of_its_pane() {
        let (f, _repo, record) = ended(|f| f.start_ms = 600_000).await;
        let mut typed = false;
        let about = || {
            typed = true;
            true
        };
        let start = f.host.start_recorded(&record, "w:1", about);
        let got = tokio::time::timeout(Duration::from_secs(20), start).await;
        assert!(got.is_err(), "{got:?}");
        assert!(typed && !f.host.restart_holds("w:1"));
    }

    #[tokio::test]
    async fn a_start_from_a_record_that_does_not_come_up_says_it_was_typed() {
        let (f, _repo, record) = ended(|f| f.start_fails = true).await;
        let got = f.host.start_recorded(&record, "w:1", || true).await;
        assert!(matches!(got, right::Outcome::Failed(_)), "{got:?}");
        assert!(!f.host.restart_holds("w:1"));
    }

    /// A list with `a` alone on it, answered, as after its server ended: `entry` over one
    /// that waits.
    async fn listed(
        change: impl FnOnce(&mut Fake),
        entry: Value,
    ) -> (Fx, tempfile::TempDir, String) {
        // Its own: every process is searched for it.
        let session = format!("sess-{}-{}", std::process::id(), ulid::Ulid::new());
        let said = session.clone();
        let (f, repo, mut record) = ended(|f| {
            f.returns = true;
            f.session = Some(said);
            change(f);
        })
        .await;
        record.fleet_session = Some(session.clone());
        crate::starts::save(&f.host.cfg.data_dir, &record);
        let mut e = json!({ "state": { "name": "wanted" }, "attempt": 1, "pane": "w:1",
            "since": chrono::Utc::now() });
        for (key, value) in entry.as_object().unwrap() {
            e[key] = value.clone();
        }
        let list = json!({ "at": chrono::Utc::now(), "said": true, "agents": { AGENT: e } });
        std::fs::write(f.host.cfg.data_dir.join("return.json"), list.to_string()).unwrap();
        (f, repo, session)
    }

    fn roomy() -> crate::heavy::Measure {
        crate::heavy::Measure {
            cores: 16,
            load_per_core: 0.0,
            memory_free: Some(64 << 30),
            memory_total: 64 << 30,
            swap_used: 0,
            swap_total: 0,
            swap_counts: false,
            pressed: false,
            on_battery: None,
        }
    }

    fn on_list(f: &Fx) -> Value {
        let text = std::fs::read(f.host.cfg.data_dir.join("return.json")).unwrap();
        serde_json::from_slice(&text).unwrap()
    }

    async fn step(f: &Fx) {
        f.host.comeback_step(roomy, chrono::Utc::now()).await;
    }

    #[tokio::test]
    async fn the_return_starts_an_agent_once_for_a_crash() {
        let (f, _repo, session) = listed(|_| {}, json!({})).await;
        step(&f).await;
        let e = on_list(&f)["agents"][AGENT].clone();
        assert_eq!(e["state"]["name"], "back", "{e}");
        assert_eq!(e["typed"], true);
        step(&f).await;
        step(&f).await;
        assert_eq!(on_list(&f)["agents"][AGENT]["gave"], true);
        let fake = f.fake.lock().unwrap();
        assert_eq!(fake.starts.len(), 1);
        assert_eq!(&args_of(&fake.starts[0])[..2], ["--resume", &session]);
    }

    #[tokio::test]
    async fn the_return_waits_for_the_guard_and_then_starts_the_agent() {
        let (f, _repo, _) = listed(|_| {}, json!({})).await;
        let away = crate::tmpdir::base().unwrap().join("no-guard");
        std::fs::create_dir_all(&away).unwrap();
        step(&f).await;
        let e = on_list(&f)["agents"][AGENT].clone();
        assert_eq!(e["state"]["name"], "held", "{e}");
        let why = e["state"]["why"].as_str().unwrap();
        assert!(why.contains("the fleet's guard is not at"), "{why}");
        {
            let fake = f.fake.lock().unwrap();
            assert!(fake.starts.is_empty() && fake.lines.is_empty());
        }
        std::fs::remove_dir(&away).unwrap();
        // The guard is there, and its entry cannot be written.
        let crate::starts::Read::Found(r) = crate::starts::read(&f.host.cfg.data_dir, AGENT) else {
            panic!("a record");
        };
        let args = r.args.unwrap();
        let file = args.iter().skip_while(|a| *a != "--settings").nth(1);
        let tmp = Path::new(file.unwrap()).with_extension("json.tmp");
        std::fs::create_dir(&tmp).unwrap();
        let later = chrono::Utc::now() + chrono::Duration::minutes(10);
        f.host.comeback_due(later).await;
        f.host.comeback_step(roomy, later).await;
        let e = on_list(&f)["agents"][AGENT].clone();
        let why = e["state"]["why"].as_str().unwrap();
        assert!(why.contains("the guard's entry"), "{e}");
        assert!(f.fake.lock().unwrap().starts.is_empty());
        std::fs::remove_dir(&tmp).unwrap();
        let later = later + chrono::Duration::minutes(10);
        f.host.comeback_due(later).await;
        f.host.comeback_step(roomy, later).await;
        assert_eq!(f.fake.lock().unwrap().starts.len(), 1, "{}", on_list(&f));
    }

    #[tokio::test]
    async fn with_the_switch_off_or_no_room_nothing_is_started() {
        let (f, _repo, _) = listed(|f| f.returns = false, json!({})).await;
        step(&f).await;
        assert!(f.fake.lock().unwrap().starts.is_empty());
        assert_eq!(on_list(&f)["agents"][AGENT]["state"]["name"], "wanted");

        let (f, _repo, _) = listed(|_| {}, json!({})).await;
        let full = || crate::heavy::Measure {
            memory_free: Some(1 << 20),
            ..roomy()
        };
        f.host.comeback_step(full, chrono::Utc::now()).await;
        assert!(f.fake.lock().unwrap().starts.is_empty());
        let waits = on_list(&f)["waiting"]["why"].clone();
        assert!(waits.as_str().unwrap().starts_with("memory"), "{waits}");
        assert!(crate::host::comeback_waits(&f.host.cfg.data_dir).is_some());
        step(&f).await;
        assert_eq!(f.fake.lock().unwrap().starts.len(), 1);
        assert!(on_list(&f)["waiting"].is_null());

        // A low battery holds no return (#2472): only the heavy queue waits for power.
        let (f, _repo, _) = listed(|_| {}, json!({})).await;
        let low = || crate::heavy::Measure {
            on_battery: Some(5),
            ..roomy()
        };
        f.host.comeback_step(low, chrono::Utc::now()).await;
        assert_eq!(f.fake.lock().unwrap().starts.len(), 1);
    }

    const OTHER: &str = "agent:h/s/other";

    /// `AGENT` is wanted, the last start ended `last` seconds before `now`, and those of `OTHER`
    /// began `starts` seconds before. `other`: the state of `OTHER`, started by this return.
    fn after_starts(
        f: &Fx,
        now: chrono::DateTime<chrono::Utc>,
        last: i64,
        starts: &[i64],
        other: Option<Value>,
    ) {
        let ago = |s: i64| now - chrono::Duration::seconds(s);
        let mut list = on_list(f);
        list["at"] = json!(ago(600));
        list["last_start"] = json!(ago(last));
        let starts = starts
            .iter()
            .map(|s| json!({ "agent": OTHER, "at": ago(*s) }));
        list["starts"] = starts.collect();
        if let Some(state) = other {
            let mut e = list["agents"][AGENT].clone();
            e["state"] = state;
            e["typed"] = true.into();
            e["gave"] = true.into();
            e["pane"] = "w:9".into();
            list["agents"][OTHER] = e;
        }
        std::fs::write(f.host.cfg.data_dir.join("return.json"), list.to_string()).unwrap();
    }

    #[tokio::test]
    async fn the_return_starts_quickly_while_there_is_room_and_no_start_fails() {
        let gone = || Some(json!({ "name": "back" }));
        let given_up = || Some(json!({ "name": "given_up", "why": "a dialog?" }));
        // Free memory of 64 GiB, the last start so many seconds ago, and how it went.
        for (free, last, other, started) in [
            (64, 2, None, 0),
            (64, 4, None, 1),
            (20, 4, None, 0),
            (20, 59, None, 0),
            (20, 61, None, 1),
            // Given up, or its program gone from its pane again.
            (64, 4, given_up(), 0),
            (64, 21, given_up(), 1),
            (64, 4, gone(), 0),
            (64, 21, gone(), 1),
        ] {
            let (f, _repo, _) = listed(|_| {}, json!({})).await;
            let now = chrono::Utc::now();
            let braked = other.is_some();
            after_starts(&f, now, last, &[last + 5], other);
            let measure = || crate::heavy::Measure {
                memory_free: Some(free << 30),
                ..roomy()
            };
            f.host.comeback_step(measure, now).await;
            let list = on_list(&f);
            let of = format!("{free} GiB, {last} s: {list}");
            assert_eq!(f.fake.lock().unwrap().starts.len(), started, "{of}");
            assert_eq!(list["braked"].is_string(), braked, "{of}");
            let noted = list["starts"].as_array().unwrap();
            let noted = noted.iter().filter(|s| s["agent"] == AGENT).count();
            assert_eq!(noted, started, "{of}");
        }
    }

    #[tokio::test]
    async fn a_start_that_came_to_nothing_slows_the_return_for_a_while() {
        // How long ago it began, whether the three begun since typed their line, and the starts.
        for (began, typed, started) in [(40, true, 0), (70, true, 1), (70, false, 0)] {
            let (f, _repo, _) = listed(|_| {}, json!({})).await;
            let now = chrono::Utc::now();
            after_starts(&f, now, 4, &[began], Some(json!({ "name": "back" })));
            let mut list = on_list(&f);
            for s in [30, 20, 10] {
                let (agent, at) = (format!("agent:h/s/{s}"), now - chrono::Duration::seconds(s));
                let start = json!({ "agent": agent, "at": at });
                list["starts"].as_array_mut().unwrap().push(start);
                let mut e = list["agents"][OTHER].clone();
                e["typed"] = typed.into();
                e["state"] = match typed {
                    true => json!({ "name": "starting" }),
                    false => json!({ "name": "held", "why": "its shell" }),
                };
                list["agents"][&agent] = e;
            }
            let file = f.host.cfg.data_dir.join("return.json");
            std::fs::write(file, list.to_string()).unwrap();
            f.host.comeback_step(roomy, now).await;
            let list = on_list(&f);
            let made = f.fake.lock().unwrap().starts.len();
            let of = format!("begun {began} s before, typed {typed}: {list}");
            assert_eq!(made, started, "{of}");
            assert_eq!(list["braked"].is_string(), started == 0, "{of}");
        }
    }

    /// Half of the memory is free as the machine reads, and not with the fresh starts counted.
    #[tokio::test]
    async fn the_gap_is_by_the_memory_as_it_reads() {
        let (f, _repo, _) = listed(|_| {}, json!({})).await;
        let now = chrono::Utc::now();
        after_starts(&f, now, 4, &[39, 29, 19, 9], None);
        let measure = || crate::heavy::Measure {
            memory_free: Some(33 << 30),
            ..roomy()
        };
        f.host.comeback_step(measure, now).await;
        assert_eq!(f.fake.lock().unwrap().starts.len(), 1, "{}", on_list(&f));
    }

    #[tokio::test]
    async fn one_started_and_stopped_on_its_account_slows_the_return() {
        use crate::event::{AgentStuck, StuckCause};
        let hour = chrono::Duration::hours(1);
        for (cause, until, old, started) in [
            (StuckCause::Account, None, false, 0),
            (StuckCause::Quota, Some(hour), false, 0),
            (StuckCause::RateLimit, Some(hour), false, 0),
            // Over, from before this return, or another stop.
            (StuckCause::RateLimit, Some(-hour), false, 1),
            (StuckCause::Account, None, true, 1),
            (StuckCause::Question, None, false, 1),
        ] {
            let (f, _repo, _) = listed(|_| {}, json!({})).await;
            comes_up(&f, OTHER, "w:9");
            let now = chrono::Utc::now();
            let stuck = AgentStuck {
                agent: OTHER.into(),
                cause: Some(cause),
                detail: "said".into(),
                until: until.map(|d| now + d),
                session: None,
            };
            by_host(&f, Known::AgentStuck(stuck));
            after_starts(&f, now, 4, &[], Some(json!({ "name": "back" })));
            if old {
                let mut list = on_list(&f);
                list["at"] = json!(now + chrono::Duration::seconds(30));
                let file = f.host.cfg.data_dir.join("return.json");
                std::fs::write(file, list.to_string()).unwrap();
            }
            f.host.comeback_step(roomy, now).await;
            let list = on_list(&f);
            let of = format!("{cause:?}, until {until:?}, old {old}: {list}");
            assert_eq!(f.fake.lock().unwrap().starts.len(), started, "{of}");
        }
    }

    #[tokio::test]
    async fn starts_of_the_last_minute_count_in_memory_and_load() {
        let floor = crate::state::Limits::default().min_memory_free;
        let little = crate::heavy::Measure {
            memory_free: Some(floor + (3 << 30)),
            ..roomy()
        };
        let loaded = crate::heavy::Measure {
            load_per_core: 0.3,
            ..roomy()
        };
        let small = crate::heavy::Measure {
            cores: 1,
            ..roomy()
        };
        let cases = [
            (little, vec![5, 15, 25, 35], "memory"),
            (little, vec![65, 75, 85, 95], ""),
            (loaded, vec![5, 15, 25, 35], "load"),
            (loaded, vec![65, 75, 85, 95], ""),
            // The next one itself is not counted: one core would never get one.
            (small, vec![], ""),
        ];
        for (measure, starts, short) in cases {
            let (f, _repo, _) = listed(|_| {}, json!({})).await;
            let file = f.host.cfg.config_dir.as_ref().unwrap().join("fleet.toml");
            let text = "[comeback]\nstart = true\n[heavy]\nmax_load_per_core = 0.5\n";
            std::fs::write(file, text).unwrap();
            let now = chrono::Utc::now();
            after_starts(&f, now, 61, &starts, None);
            f.host.comeback_step(|| measure, now).await;
            let why = on_list(&f)["waiting"]["why"].clone();
            let made = f.fake.lock().unwrap().starts.len();
            assert_eq!(made, usize::from(short.is_empty()), "{starts:?}: {why}");
            if !short.is_empty() {
                let why = why.as_str().unwrap();
                assert!(why.starts_with(short), "{why}");
                assert!(why.ends_with("4 just started counted in"), "{why}");
            }
        }
    }

    #[tokio::test]
    async fn a_heavy_section_with_no_load_ceiling_holds_no_return() {
        let busy = || crate::heavy::Measure {
            load_per_core: 1.0,
            ..roomy()
        };
        let full = || crate::heavy::Measure {
            memory_free: Some(1 << 20),
            ..roomy()
        };
        let set = |f: &Fx, heavy: &str| {
            let file = f.host.cfg.config_dir.as_ref().unwrap().join("fleet.toml");
            let text = format!("[comeback]\nstart = true\n[heavy]\n{heavy}\n");
            std::fs::write(file, text).unwrap();
        };
        let waits = |f: &Fx| on_list(f)["waiting"]["why"].to_string();

        let (f, _repo, _) = listed(|_| {}, json!({})).await;
        set(&f, "min_battery_percent = 5");
        f.host.comeback_step(full, chrono::Utc::now()).await;
        assert!(waits(&f).contains("memory"), "{}", waits(&f));
        assert!(f.fake.lock().unwrap().starts.is_empty());
        f.host.comeback_step(busy, chrono::Utc::now()).await;
        assert_eq!(f.fake.lock().unwrap().starts.len(), 1, "{}", waits(&f));

        // A ceiling that is set holds it as before.
        let (f, _repo, _) = listed(|_| {}, json!({})).await;
        set(&f, "max_load_per_core = 0.5");
        f.host.comeback_step(busy, chrono::Utc::now()).await;
        assert!(waits(&f).contains("load"), "{}", waits(&f));
        assert!(f.fake.lock().unwrap().starts.is_empty());
    }

    #[tokio::test]
    async fn a_coordinator_is_not_started_beside_another_or_at_once_with_the_hub_away() {
        let coordinator = |f: &Fx| {
            let read = crate::starts::read(&f.host.cfg.data_dir, AGENT);
            let crate::starts::Read::Found(mut r) = read else {
                panic!("{read:?}");
            };
            r.source = crate::starts::Source::Coordinator;
            crate::starts::save(&f.host.cfg.data_dir, &r);
        };
        let held = |f: &Fx| on_list(f)["agents"][AGENT]["state"]["why"].clone();

        // The hub is away, and nobody else is seen up: it waits, then starts.
        let (f, _repo, _) = listed(|_| {}, json!({})).await;
        coordinator(&f);
        step(&f).await;
        assert!(
            held(&f).as_str().unwrap().contains("not known"),
            "{}",
            held(&f)
        );
        assert!(f.fake.lock().unwrap().starts.is_empty());
        let mut list = on_list(&f);
        list["at"] = json!(chrono::Utc::now() - chrono::Duration::hours(1));
        list["agents"][AGENT]["state"] = json!({ "name": "wanted" });
        list["agents"][AGENT]["not_before"] = Value::Null;
        std::fs::write(f.host.cfg.data_dir.join("return.json"), list.to_string()).unwrap();
        step(&f).await;
        assert_eq!(f.fake.lock().unwrap().starts.len(), 1, "{}", held(&f));

        // One of another host is up: held and named, also with the hub there.
        let (f, _repo, _) = listed(|_| {}, json!({})).await;
        coordinator(&f);
        let other = "agent:elsewhere/s/root";
        let host = Actor {
            kind: ActorKind::Host,
            id: "host:elsewhere".into(),
        };
        let health = json!({ "type": "host.health", "data": {
            "host": "elsewhere", "disk_free": 1, "disk_total": 2, "agents": 1 } });
        let up = json!({ "type": "agent.up", "data": {
            "agent": other, "host": "elsewhere", "kind": "claude", "pane": "p",
            "state": "idle" } });
        let role = json!({ "type": "agent.role", "data": {
            "agent": other, "level": "root-coordinator" } });
        let event = |f: &Fx, json: Value| {
            let body: Known = serde_json::from_value(json).unwrap();
            f.append(Envelope::new(host.clone(), "p", body).into_event());
        };
        for json in [health, up.clone(), role.clone()] {
            event(&f, json);
        }
        step(&f).await;
        let why = held(&f);
        assert!(why.as_str().unwrap().contains(other), "{why}");
        assert!(f.fake.lock().unwrap().starts.is_empty());

        // Its host was not heard of: a machine that is gone holds nothing.
        let (f, _repo, _) = listed(|_| {}, json!({})).await;
        coordinator(&f);
        event(&f, up);
        event(&f, role);
        let mut list = on_list(&f);
        list["at"] = json!(chrono::Utc::now() - chrono::Duration::hours(1));
        std::fs::write(f.host.cfg.data_dir.join("return.json"), list.to_string()).unwrap();
        step(&f).await;
        assert_eq!(f.fake.lock().unwrap().starts.len(), 1, "{}", held(&f));
    }

    /// `AGENT` back after a crash that took its task, with `blockers` held: the log of the hub
    /// once the return has given back what it held, and the id of the first `task.assigned`.
    /// `unread`: a tell of that sender and kind to it, sent before and rung so many times. A
    /// `TICK` is the coordinator's, so `AGENT` is the coordinator then.
    async fn given_back(
        blockers: Value,
        unread: Option<(ActorKind, &str, &str, u32)>,
    ) -> (Value, Vec<crate::event::Event>, String) {
        let dir = tempfile::tempdir().unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let store = Store::open(&dir.path().join("hub.db")).unwrap();
        let app = crate::hub::router(crate::hub::Hub::new(store).unwrap(), "t".into());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

        let entry = json!({ "state": { "name": "back" }, "typed": true,
            "holds": { "tasks": [TASK], "blockers": blockers } });
        let (f, _repo, _) = listed(|f| f.hub = Some(base), entry).await;
        // In both, as the sync would: the hub orders it, the host folds it.
        let put = async |kind: ActorKind, id: &str, body: Value, re: Option<String>| {
            let body: Known = serde_json::from_value(body).unwrap();
            let mut e = Envelope::new(
                Actor {
                    kind,
                    id: id.into(),
                },
                "p",
                body,
            );
            e.re = re;
            e.task = e.body.type_name().starts_with("task.").then(|| TASK.into());
            if e.body.type_name() == "task.assigned" {
                f.host.client.write_exclusive(&e).await.unwrap();
            } else {
                f.host.client.write(&e).await.unwrap();
            }
            let event = e.into_event();
            let id = event.id.clone();
            f.append(event);
            id
        };
        let by_host = async |body: Value| put(ActorKind::Host, "host:h", body, None).await;
        let up = json!({ "type": "agent.up", "data": {
            "agent": AGENT, "host": "h", "kind": "claude", "pane": "w:1", "state": "idle" } });
        by_host(up.clone()).await;
        by_host(json!({ "type": "task.created", "data": { "title": "t" } })).await;
        let given = json!({ "type": "task.assigned", "data": { "agent": AGENT } });
        let first = by_host(given).await;
        let down = json!({ "type": "agent.down", "data": {
            "agent": AGENT, "reason": "gone from herdr" } });
        by_host(down).await;
        by_host(up).await;
        if let Some((by, id, kind, rings)) = unread {
            if kind == "TICK" {
                let role = json!({ "type": "agent.role", "data": {
                    "agent": AGENT, "level": "root-coordinator" } });
                by_host(role).await;
            }
            let tell = json!({ "type": "msg.sent", "data": {
                "to": AGENT, "kind": kind, "ref": "x", "text": "before" } });
            let sent = put(by, id, tell, None).await;
            for n in 1..=rings {
                let rung = json!({ "type": "msg.delivered", "data": {
                    "to": AGENT, "observed": "working", "attempts": n, "ack": true } });
                put(ActorKind::Host, "host:h", rung, Some(sent.clone())).await;
            }
            let state = f.host.view().unwrap().state.clone();
            let unread = state.unread().get(&sent).map(|u| u.rings);
            assert_eq!(unread, (rings > 0).then_some(rings));
        }
        for _ in 0..3 {
            step(&f).await;
        }
        let log = f.host.client.events_after(None).await.unwrap();
        (on_list(&f)["agents"][AGENT].clone(), log, first)
    }

    const TASK: &str = "task:r/1";

    /// The events of `log` of that type, as JSON.
    fn of_type(log: &[crate::event::Event], kind: &str) -> Vec<Value> {
        let all = log.iter().map(|e| serde_json::to_value(e).unwrap());
        all.filter(|e| e["type"] == kind).collect()
    }

    #[tokio::test]
    async fn an_agent_that_is_back_gets_its_work_and_is_told_once() {
        let gone = json!({ "gone": { "task": TASK, "what": "the build machine" } });
        let (entry, log, first) = given_back(gone, None).await;
        assert_eq!(entry["gave"], true);
        assert_eq!(entry["settled"], json!([TASK, "gone"]));
        let assigned = of_type(&log, "task.assigned");
        assert_eq!(assigned.len(), 2);
        assert_eq!(assigned[1]["re"], json!(first));
        assert_eq!(of_type(&log, "blocker.raised").len(), 1);
        // A blocker waits on it, so it stands quietly.
        assert!(of_type(&log, "msg.sent").is_empty());
    }

    /// #2548: a host's `INFO` never rings, so the agent stood idle with its open task. What else
    /// it has unread gives it a turn late or never, and says nothing of the crash.
    #[tokio::test]
    async fn an_agent_that_is_back_with_open_work_gets_one_turn_whatever_is_unread() {
        let lead = (ActorKind::Agent, "agent:h/s/lead");
        let host = (ActorKind::Host, "host:h");
        for unread in [
            None,
            Some((lead.0, lead.1, "ASK", 0)),
            // Rung again only 20 minutes after the third.
            Some((lead.0, lead.1, "ASK", 3)),
            Some((host.0, host.1, "INFO", 0)),
            // The coordinator's, which waits for its digest.
            Some((host.0, host.1, "TICK", 0)),
        ] {
            let (_, log, _) = given_back(json!({}), unread).await;
            let sent = of_type(&log, "msg.sent");
            let kind = |e: &&Value| e["data"]["kind"] == "BACK";
            let back: Vec<_> = sent.iter().filter(kind).collect();
            assert_eq!(back.len(), 1, "{unread:?}: {sent:?}");
            let text = back[0]["data"]["text"].as_str().unwrap();
            assert!(text.contains(TASK), "{text}");
        }
    }

    #[tokio::test]
    async fn a_workspace_already_open_on_the_folder_is_not_typed_into_or_closed() {
        let (f, _repo, _) = listed(|f| f.pane_gone = true, json!({})).await;
        step(&f).await;
        let e = on_list(&f)["agents"][AGENT].clone();
        assert_eq!(e["state"]["name"], "held", "{e}");
        assert!(
            e["state"]["why"].as_str().unwrap().contains("already open"),
            "{e}"
        );
        let fake = f.fake.lock().unwrap();
        assert!(fake.lines.is_empty() && fake.closed.is_empty() && fake.starts.is_empty());
    }

    #[tokio::test]
    async fn one_card_stays_while_an_entry_is_open_and_goes_with_its_list() {
        let given_up = json!({ "state": { "name": "given_up", "why": "w" } });
        let (f, _repo, _) = listed(|_| {}, given_up).await;
        let cards = |f: &Fx| {
            let view = f.host.view().unwrap();
            let open = view.state.asks.values().filter(|a| a.open().is_some());
            open.count()
        };
        let pass = async |f: &Fx| {
            let state = f.host.view().unwrap().state.clone();
            f.host
                .comeback_unreturned(&state, &mut Default::default())
                .await;
        };
        let write = |f: &Fx, list: &Value| {
            std::fs::write(f.host.cfg.data_dir.join("return.json"), list.to_string()).unwrap();
        };
        pass(&f).await;
        pass(&f).await;
        assert_eq!(cards(&f), 1);
        // Between two holds nobody is named, and it stays.
        let mut list = on_list(&f);
        list["agents"][AGENT]["state"] = json!({ "name": "wanted" });
        write(&f, &list);
        pass(&f).await;
        assert_eq!(cards(&f), 1);
        // Another crash makes another list: the old card goes.
        list["at"] = json!(chrono::Utc::now() - chrono::Duration::hours(1));
        list["carded"] = json!(false);
        write(&f, &list);
        pass(&f).await;
        assert_eq!(cards(&f), 0);
        list["agents"][AGENT]["state"] = json!({ "name": "given_up", "why": "w" });
        write(&f, &list);
        pass(&f).await;
        assert_eq!(cards(&f), 1);
        list["agents"][AGENT]["state"] = json!({ "name": "back" });
        write(&f, &list);
        pass(&f).await;
        assert_eq!(cards(&f), 0);
    }

    /// Its program runs in its pane, and its start was given up as it never came to its prompt.
    async fn at_a_dialog() -> (Fx, tempfile::TempDir) {
        let (f, repo, _) = listed(|_| {}, json!({})).await;
        step(&f).await;
        give_up(&f);
        f.fake.lock().unwrap().dialog = true;
        (f, repo)
    }

    fn give_up(f: &Fx) {
        let mut list = on_list(f);
        let why = "it did not come back at its prompt (a dialog?)";
        list["agents"][AGENT]["state"] = json!({ "name": "given_up", "why": why });
        std::fs::write(f.host.cfg.data_dir.join("return.json"), list.to_string()).unwrap();
    }

    #[tokio::test]
    async fn one_given_up_at_a_dialog_is_back_once_its_prompt_or_a_turn_is_seen() {
        let (f, _repo) = at_a_dialog().await;
        let mut looked = Default::default();
        let look = async || {
            f.host.comeback_due(chrono::Utc::now()).await;
            let name = on_list(&f)["agents"][AGENT]["state"]["name"].clone();
            // The next listing makes the one of the other.
            match name == "unlisted" {
                true => "back".into(),
                false => name,
            }
        };
        for unread in [false, true] {
            f.fake.lock().unwrap().unread = unread;
            for _ in 0..2 {
                assert_eq!(look().await, "given_up", "unread {unread}");
                passes(&f, &mut looked, 1).await;
            }
        }
        // Nobody is up to hear of it here: one card, with the place and nothing of the screen.
        let said: Vec<_> = (f.events().into_iter())
            .filter_map(|k| match k {
                Known::AskRaised(a) => a.context,
                _ => None,
            })
            .collect();
        assert_eq!(said.len(), 1, "{said:?}");
        assert!(said[0].contains("at its prompt (a dialog?), in pane w:1"));
        assert!(!said[0].contains("Background work"), "{said:?}");

        // Its prompt is there, and cannot be read: that proves nothing.
        f.fake.lock().unwrap().dialog = false;
        assert_eq!(look().await, "given_up");
        f.fake.lock().unwrap().unread = false;
        assert_eq!(look().await, "back");

        give_up(&f);
        {
            let mut fake = f.fake.lock().unwrap();
            fake.dialog = true;
            fake.status = "working".into();
        }
        assert_eq!(look().await, "back");
    }

    #[tokio::test]
    async fn a_kind_whose_start_waits_for_no_input_box_is_not_asked_for_one() {
        let (f, _repo) = at_a_dialog().await;
        for (kind, shows) in [("claude", false), ("codex", true), ("devin", true)] {
            assert_eq!(f.host.prompt_shows("w:1", kind).await, shows, "{kind}");
        }
    }

    const ROOT: &str = "agent:h/s/coordinator";

    fn by_host(f: &Fx, body: Known) -> String {
        let by = Actor {
            kind: ActorKind::Host,
            id: "host:h".into(),
        };
        let event = Envelope::new(by, "p", body).into_event();
        let id = event.id.clone();
        f.append(event);
        id
    }

    /// `AGENT` leads under the coordinator `ROOT`, which is up only after `root_up`.
    fn under_a_coordinator(f: &Fx) {
        use crate::event::{AgentRole, Level};
        for (agent, level, lead) in [
            (ROOT, Level::RootCoordinator, None),
            (AGENT, Level::DomainLead, Some(ROOT.to_string())),
        ] {
            let role = Known::AgentRole(AgentRole {
                agent: agent.into(),
                level: Some(level),
                lead,
                domain: None,
            });
            let actor = Actor {
                kind: ActorKind::Agent,
                id: agent.into(),
            };
            f.append(Envelope::new(actor, "p", role).into_event());
        }
    }

    fn root_up(f: &Fx) {
        comes_up(f, ROOT, "w:2");
    }

    fn comes_up(f: &Fx, agent: &str, pane: &str) {
        let up = AgentUp {
            agent: agent.into(),
            host: "h".into(),
            kind: Some("claude".into()),
            state: AgentState::Idle,
            pane: Some(pane.into()),
        };
        by_host(f, Known::AgentUp(up));
    }

    /// The card that no coordinator is up (#3163) holds back a coordinator's line alone.
    #[tokio::test]
    async fn the_card_that_no_coordinator_is_up_hides_no_other_agent() {
        let (f, _repo) = at_a_dialog().await;
        under_a_coordinator(&f);
        let none_up = json!({ "question": "No coordinator runs", "options": [],
            "cause": "comeback:coordinator@h" });
        let none_up = by_host(
            &f,
            Known::AskRaised(serde_json::from_value(none_up).unwrap()),
        );
        let named = async || {
            passes(&f, &mut Default::default(), 1).await;
            let view = f.host.view().unwrap();
            let open = view
                .state
                .asks
                .values()
                .filter_map(|a| a.open()?.context.clone());
            let open: Vec<String> = open.collect();
            assert_eq!(open.len(), 1, "{open:?}");
            [ROOT, AGENT].map(|a| open[0].contains(&format!("{a}: ")))
        };
        // It is gone: that is the other card's.
        let mut list = on_list(&f);
        list["agents"][ROOT] = list["agents"][AGENT].clone();
        std::fs::write(f.host.cfg.data_dir.join("return.json"), list.to_string()).unwrap();
        assert_eq!(named().await, [false, true]);
        // Its program is there, at a dialog: its line comes once the other card is gone.
        root_up(&f);
        assert_eq!(named().await, [false, true]);
        let over = json!({ "reason": "a coordinator is up" });
        let over = Known::AskWithdrawn(serde_json::from_value(over).unwrap());
        let by = Actor {
            kind: ActorKind::Host,
            id: "host:h".into(),
        };
        f.append(Envelope::new(by, "p", over).re(&none_up).into_event());
        assert_eq!(named().await, [true, true]);
    }

    /// Exactly one that is up hears of one that is stuck, or the one card of the crash names it.
    #[tokio::test]
    async fn of_one_given_up_somebody_up_hears_or_the_card_names_it() {
        let (f, _repo) = at_a_dialog().await;
        under_a_coordinator(&f);
        root_up(&f);
        let entry = on_list(&f)["agents"][AGENT].clone();
        let mut looked = Default::default();
        // Who is stuck, whom the open card names, how many were told of `AGENT` by then, and how
        // many cards were ever raised.
        for (stuck, card, told, raised) in [
            // Only the coordinator, with its lead up: a person's, and nobody is told.
            (&[ROOT][..], Some(&[ROOT][..]), 0, 1),
            // The lead too, later: the card is made anew with both.
            (&[ROOT, AGENT], Some(&[ROOT, AGENT]), 0, 2),
            // The coordinator is back: no card, and it hears of its lead.
            (&[AGENT], None, 1, 2),
            (&[], None, 1, 2),
            // Both at once.
            (&[ROOT, AGENT], Some(&[ROOT, AGENT]), 1, 3),
            (&[], None, 1, 3),
        ] {
            let mut list = on_list(&f);
            for agent in [ROOT, AGENT] {
                let mut e = entry.clone();
                if !stuck.contains(&agent) {
                    e["state"] = json!({ "name": "back" });
                }
                list["agents"][agent] = e;
            }
            let file = f.host.cfg.data_dir.join("return.json");
            std::fs::write(file, list.to_string()).unwrap();
            // One pass does it, and the next on the same list changes nothing.
            for _ in 0..2 {
                passes(&f, &mut looked, 1).await;
                let view = f.host.view().unwrap();
                let open: Vec<String> = (view.state.asks.values())
                    .filter_map(|a| a.open()?.context.clone())
                    .collect();
                assert_eq!(
                    open.len(),
                    usize::from(card.is_some()),
                    "{stuck:?}: {open:?}"
                );
                for agent in [ROOT, AGENT] {
                    let on = open.iter().any(|c| c.contains(&format!("{agent}: ")));
                    let wanted = card.is_some_and(|c| c.contains(&agent));
                    assert_eq!(on, wanted, "{stuck:?}: {open:?}");
                }
                let tells = f.told("BLOCKED");
                assert_eq!(tells.len(), told, "{stuck:?}: {tells:?}");
                let right = |m: &MsgSent| m.to == ROOT && m.text.contains("in pane w:1");
                assert!(tells.iter().all(right), "{tells:?}");
                let cards = f
                    .events()
                    .into_iter()
                    .filter(|k| matches!(k, Known::AskRaised(_)));
                assert_eq!(cards.count(), raised, "{stuck:?}");
            }
        }
    }

    /// The list as made `min` minutes ago, with `agent` alone on it, held or waiting for room.
    fn waits_since(f: &Fx, agent: &str, held: bool, min: i64) {
        let at = chrono::Utc::now() - chrono::Duration::minutes(min);
        let mut list = on_list(f);
        let mut e = (list["agents"].as_object().unwrap().values().next().unwrap()).clone();
        e["state"] = match held {
            true => json!({ "name": "held", "why": "it may run already" }),
            false => json!({ "name": "wanted" }),
        };
        list["at"] = json!(at);
        list["waiting"] = match held {
            true => Value::Null,
            false => json!({ "since": at, "why": "memory" }),
        };
        list["agents"] = json!({ agent: e });
        std::fs::write(f.host.cfg.data_dir.join("return.json"), list.to_string()).unwrap();
    }

    #[tokio::test]
    async fn of_one_held_one_that_is_up_hears_early_and_the_person_later() {
        // Who waits and for what, whether one is up to hear, and after how many minutes what was
        // said: how many tells, and how many cards, each after two passes.
        for (agent, held, up, said) in [
            (AGENT, true, true, [(3, 0, 0), (5, 1, 0), (16, 1, 0)]),
            (AGENT, true, false, [(3, 0, 0), (5, 0, 0), (16, 0, 1)]),
            (AGENT, false, true, [(3, 0, 0), (5, 0, 0), (16, 1, 0)]),
            (ROOT, true, true, [(3, 0, 0), (5, 0, 0), (16, 1, 0)]),
        ] {
            let (f, _repo, _) = listed(|_| {}, json!({})).await;
            under_a_coordinator(&f);
            if up {
                match agent == ROOT {
                    true => comes_up(&f, AGENT, "w:1"),
                    false => root_up(&f),
                }
            }
            let mut looked = Default::default();
            for (min, tells, cards) in said {
                waits_since(&f, agent, held, min);
                passes(&f, &mut looked, 2).await;
                let told = f.told("BLOCKED");
                let of = format!("{agent}, held {held}, up {up}, {min} min: {told:?}");
                assert_eq!(told.len(), tells, "{of}");
                let raised = f.events().into_iter();
                let raised = raised.filter(|k| matches!(k, Known::AskRaised(_)));
                assert_eq!(raised.count(), cards, "{of}");
            }
        }
    }

    /// Held, started once the hold ended, and given up at a dialog: the second is news.
    #[tokio::test]
    async fn who_heard_of_one_held_hears_once_more_when_its_start_is_given_up() {
        let (f, _repo, _) = listed(|_| {}, json!({})).await;
        under_a_coordinator(&f);
        root_up(&f);
        // Every pass is a host just started, which knows only what is on the disk.
        let told = async || {
            passes(&f, &mut Default::default(), 1).await;
            f.told("BLOCKED")
        };
        for min in [5, 6, 16] {
            waits_since(&f, AGENT, true, min);
            let told = told().await;
            assert_eq!(told.len(), 1);
        }
        let mut list = on_list(&f);
        list["agents"][AGENT]["state"] = json!({ "name": "given_up", "why": "a dialog?" });
        std::fs::write(f.host.cfg.data_dir.join("return.json"), list.to_string()).unwrap();
        for _ in 0..3 {
            let told = told().await;
            assert_eq!(told.len(), 2, "{told:?}");
            assert!(told[1].text.contains("a dialog?"), "{told:?}");
        }
        // An older host reads the same list of names, and finds the agent's own there.
        let names = std::fs::read(f.host.cfg.data_dir.join("starts-told.json")).unwrap();
        let names: Vec<String> = serde_json::from_slice(&names).unwrap();
        assert!(names.iter().any(|n| n == AGENT), "{names:?}");
    }

    #[tokio::test]
    async fn one_that_comes_up_later_still_hears_once_of_one_held() {
        let (f, _repo, _) = listed(|_| {}, json!({})).await;
        under_a_coordinator(&f);
        let mut looked = Default::default();
        waits_since(&f, AGENT, true, 5);
        passes(&f, &mut looked, 1).await;
        assert!(f.told("BLOCKED").is_empty());
        root_up(&f);
        passes(&f, &mut looked, 2).await;
        let told = f.told("BLOCKED");
        assert_eq!(told.len(), 1, "{told:?}");
        assert_eq!(told[0].to, ROOT);
    }

    #[tokio::test]
    async fn a_start_lost_with_the_host_is_typed_again_only_if_its_line_never_was() {
        let before = chrono::Utc::now() - chrono::Duration::hours(1);
        for (typed, after, starts) in [(true, "given_up", 0), (false, "back", 1)] {
            let lost = json!({ "state": { "name": "starting" }, "since": before,
                "tries": 1, "typed": typed });
            let (f, _repo, _) = listed(|_| {}, lost).await;
            f.host.comeback_due(chrono::Utc::now()).await;
            step(&f).await;
            let e = on_list(&f)["agents"][AGENT].clone();
            assert_eq!(e["state"]["name"], after, "typed {typed}: {e}");
            assert_eq!(f.fake.lock().unwrap().starts.len(), starts, "typed {typed}");
        }
    }

    #[tokio::test]
    async fn a_program_that_appears_elsewhere_during_the_setup_holds_the_start() {
        let (f, _repo, session) = listed(|_| {}, json!({})).await;
        f.fake.lock().unwrap().survivor = Some(session);
        step(&f).await;
        let child = f.fake.lock().unwrap().survived.take();
        let mut child = child.expect("it was started during the setup");
        child.kill().unwrap();
        child.wait().unwrap();
        let e = on_list(&f)["agents"][AGENT].clone();
        assert_eq!(e["state"]["name"], "held", "{e}");
        let why = e["state"]["why"].as_str().unwrap();
        for part in [
            "may run already: look at it, do not end it",
            "starts the agent once that process has ended",
            "do not start it anew or hand its task on before",
        ] {
            assert!(why.contains(part), "{part}: {why}");
        }
        // Nothing typed, so the one try of this crash is not used.
        assert!(e["typed"] != true);
        assert!(f.fake.lock().unwrap().starts.is_empty());
    }

    #[tokio::test]
    async fn an_entry_overtaken_between_two_tries_types_no_more() {
        let (f, _repo, _) = listed(|f| f.start_fails = true, json!({})).await;
        let file = f.host.cfg.data_dir.join("return.json");
        let beside = move || {
            let mut list: Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
            list["agents"][AGENT]["attempt"] = json!(9);
            std::fs::write(&file, list.to_string()).unwrap();
        };
        f.fake.lock().unwrap().at_start = Some(Box::new(beside));
        step(&f).await;
        assert_eq!(f.fake.lock().unwrap().starts.len(), 1);
        // The later attempt's entry is left as it was found.
        let e = on_list(&f)["agents"][AGENT].clone();
        assert_eq!(e["attempt"], 9, "{e}");
        assert_eq!(e["state"]["name"], "starting", "{e}");
    }

    #[tokio::test]
    async fn the_switch_turned_off_between_two_tries_types_no_more() {
        let (f, _repo, _) = listed(|f| f.start_fails = true, json!({})).await;
        let dir = f.host.cfg.config_dir.clone().unwrap();
        let beside = move || std::fs::write(dir.join("fleet.toml"), "").unwrap();
        f.fake.lock().unwrap().at_start = Some(Box::new(beside));
        step(&f).await;
        assert_eq!(f.fake.lock().unwrap().starts.len(), 1);
        let e = on_list(&f)["agents"][AGENT].clone();
        assert_eq!(e["state"]["name"], "given_up", "{e}");
        let why = e["state"]["why"].as_str().unwrap();
        assert!(why.starts_with("the switch of the return is off"), "{why}");
    }

    #[tokio::test]
    async fn a_program_that_appears_between_two_tries_is_not_started_beside() {
        let (f, _repo, session) = listed(|f| f.start_fails = true, json!({})).await;
        f.fake.lock().unwrap().survivor_at_start = Some(session);
        step(&f).await;
        let child = f.fake.lock().unwrap().survived.take();
        let mut child = child.expect("it was started by the first try");
        child.kill().unwrap();
        child.wait().unwrap();
        // One try typed, and none after the program turned up.
        assert_eq!(f.fake.lock().unwrap().starts.len(), 1);
        let e = on_list(&f)["agents"][AGENT].clone();
        assert_eq!(e["state"]["name"], "given_up", "{e}");
        let why = e["state"]["why"].as_str().unwrap();
        assert!(why.contains("may run already"), "{why}");
        assert!(why.ends_with("its line is not typed again"), "{why}");
        assert_eq!(e["typed"], true);
    }

    #[tokio::test]
    async fn a_program_that_is_not_proved_the_fleets_is_named_to_the_lead_and_not_touched() {
        let (f, _repo) = bare(|f| f.session = Some("another".into())).await;
        let mut looked = Default::default();
        passes(&f, &mut looked, 2).await;
        assert!(f.fake.lock().unwrap().prompts.is_empty());
        let told = f.told("BLOCKED");
        assert!(!told.is_empty());
        assert!(told[0].text.contains("not the one proved"), "{told:?}");
        passes(&f, &mut looked, 1).await;
        assert_eq!(f.told("BLOCKED").len(), told.len());
    }

    #[tokio::test]
    async fn one_that_is_not_at_rest_is_left_alone_and_stays_due() {
        for change in [
            (|f: &mut Fake| f.status = "working".into()) as fn(&mut Fake),
            |f| f.typed = "half a line".into(),
            |f| f.below = "dialog-after-exit".into(),
        ] {
            let (f, _repo) = bare(|f| {
                change(f);
                f.stays = f.below == "dialog-after-exit";
            })
            .await;
            passes(&f, &mut Default::default(), 1).await;
            assert!(f.fake.lock().unwrap().starts.is_empty());
            assert!(matches!(
                stage(&f),
                Some(crate::right::Stage::Due { tries: 0, .. })
            ));
            assert!(f.host.restarts.lock().unwrap().runs.is_empty());
        }
    }

    #[tokio::test]
    async fn with_no_shell_left_after_exit_nothing_is_typed_and_the_hold_ends() {
        let (f, _repo) = bare(|f| f.no_shell = true).await;
        passes(&f, &mut Default::default(), 2).await;
        let fake = f.fake.lock().unwrap();
        assert!(fake.lines.is_empty(), "{:?}", fake.lines);
        assert!(fake.starts.is_empty());
        drop(fake);
        assert!(!f.host.restart_holds("w:1"));
        assert!(matches!(
            stage(&f),
            Some(crate::right::Stage::GivenUp { .. })
        ));
        assert!(
            f.told("BLOCKED")
                .iter()
                .any(|m| m.text.contains("no shell"))
        );
    }

    #[tokio::test]
    async fn three_starts_that_fail_end_the_hold_and_tell_the_lead_the_way_back() {
        let (f, _repo) = bare(|f| f.start_fails = true).await;
        passes(&f, &mut Default::default(), 3).await;
        assert_eq!(f.fake.lock().unwrap().starts.len(), 3);
        assert!(!f.host.restart_holds("w:1"));
        // The agent is down, so its tasks go the usual way.
        let down = |k: &Known| matches!(k, Known::AgentDown(d) if d.agent == AGENT);
        assert!(f.events().iter().any(down));
        assert!(matches!(
            stage(&f),
            Some(crate::right::Stage::GivenUp { .. })
        ));
        let told = f.told("BLOCKED");
        assert!(
            told.iter().any(|m| m.text.contains("Recover it with")),
            "{told:?}"
        );
    }

    #[tokio::test]
    async fn a_run_the_host_stopped_under_counts_as_a_try() {
        let (f, _repo) = bare(|f| f.status = "working".into()).await;
        let at = Utc::now();
        for n in 1..=3 {
            f.host.right_move(AGENT, &crate::right::Move::Seen(at));
            f.host
                .right_move(AGENT, &crate::right::Move::Begin("gone".into(), Utc::now()));
            f.host.right_move(AGENT, &crate::right::Move::Cut);
            match stage(&f) {
                Some(crate::right::Stage::Due { tries, .. }) => assert_eq!(tries, n),
                other => assert!(n == 3, "{n}: {other:?}"),
            }
        }
        assert_eq!(super::right::load(&f.host.cfg.data_dir).len(), 1);
    }

    #[tokio::test]
    async fn a_coordinator_is_started_only_on_a_yes_from_the_seat() {
        for (seat, started, said) in [
            (None, true, false),
            (
                Some(
                    r#"{"version":1,"attempt":"a","state":"agreed","session":"s",
                "program":"claude","url":"u","token_file":"/t"}"#,
                ),
                false,
                false,
            ),
            (Some("{"), false, true),
        ] {
            let (f, _repo) = bare(|_| {}).await;
            let data = f.host.cfg.data_dir.clone();
            let crate::starts::Read::Found(mut r) = crate::starts::read(&data, AGENT) else {
                panic!("no record");
            };
            r.source = crate::starts::Source::Coordinator;
            crate::starts::save(&data, &r);
            if let Some(text) = seat {
                std::fs::write(crate::seat::path(&data), text).unwrap();
            }
            passes(&f, &mut Default::default(), 2).await;
            assert_eq!(
                !f.fake.lock().unwrap().starts.is_empty(),
                started,
                "{seat:?}"
            );
            assert_eq!(!f.told("BLOCKED").is_empty(), said, "{seat:?}");
        }
    }

    /// #2409: the settings restart of the coordinator waits before `/exit` while no successor
    /// may be started, and goes on by itself once it may.
    #[tokio::test]
    async fn a_coordinator_is_not_told_to_exit_while_a_note_of_an_earlier_one_stands() {
        let (f, _repo) = bare(|_| {}).await;
        let data = f.host.cfg.data_dir.clone();
        let crate::starts::Read::Found(mut r) = crate::starts::read(&data, AGENT) else {
            panic!("no record");
        };
        r.source = crate::starts::Source::Coordinator;
        crate::starts::save(&data, &r);
        // Of a program that keeps no records: whether it runs stays not known.
        let other = crate::ended::Held {
            kind: "nothing".into(),
            pid: 1,
            started: chrono::Utc::now(),
            session: "other".into(),
            folder: data.clone(),
            folder_set: None,
            program: data.join("x"),
            sees_shells: true,
            marks: Default::default(),
        };
        crate::ended::unproved::add(&data, &other).unwrap();

        passes(&f, &mut Default::default(), 2).await;

        assert!(f.fake.lock().unwrap().prompts.is_empty());
        assert!(f.fake.lock().unwrap().starts.is_empty());
        crate::ended::unproved::forget(&data).unwrap();
        passes(&f, &mut Default::default(), 2).await;
        assert!(!f.fake.lock().unwrap().starts.is_empty());
    }

    #[tokio::test]
    async fn one_message_names_all_of_a_leads_agents_and_each_lead_has_its_own() {
        let f = fx(|_| {}).await;
        let agents = ["agent:h/s/one", "agent:h/s/two", "agent:h/s/three"];
        for (n, agent) in agents.into_iter().enumerate() {
            let lead = if n < 2 {
                "agent:h/s/l1"
            } else {
                "agent:h/s/l2"
            };
            never_came_up_asked(&f, agent, (ActorKind::Agent, lead));
            owns_a_task(&f, agent, &format!("task:p/{n}"), false);
        }
        f.host.keep_starts(&mut Default::default()).await;
        let mut told = f.told("BLOCKED");
        told.sort_by(|a, b| a.to.cmp(&b.to));
        let to: Vec<&str> = told.iter().map(|m| m.to.as_str()).collect();
        assert_eq!(to, ["agent:h/s/l1", "agent:h/s/l2"], "{told:?}");
        assert!(told[0].text.contains(agents[0]) && told[0].text.contains(agents[1]));
        assert!(told[1].text.contains(agents[2]) && !told[1].text.contains(agents[0]));
    }

    #[tokio::test]
    async fn a_run_cut_off_after_exit_ends_the_hold_and_is_given_up() {
        let (f, _repo) = bare(|_| {}).await;
        f.host
            .right_move(AGENT, &crate::right::Move::Seen(Utc::now()));
        f.host
            .right_move(AGENT, &crate::right::Move::Begin("cut".into(), Utc::now()));
        let run = Run {
            agent: AGENT.into(),
            by: AGENT.into(),
            project: "p".into(),
            pane: "w:1".into(),
            phase: Phase::AtShell,
            recover: String::new(),
            proof: None,
            right: true,
        };
        f.host
            .restarts
            .lock()
            .unwrap()
            .runs
            .insert("cut".into(), run);
        assert!(f.host.restart_holds("w:1"));
        f.host.restarts_serve().await;
        assert!(!f.host.restart_holds("w:1"));
        assert!(matches!(
            stage(&f),
            Some(crate::right::Stage::GivenUp { .. })
        ));
    }

    #[tokio::test]
    async fn a_draining_host_types_nothing_and_leaves_it_due() {
        let (f, _repo) = bare(|_| {}).await;
        let deadline = tokio::time::Instant::now() + Duration::from_secs(60);
        assert!(f.host.drain("c".into(), deadline));
        passes(&f, &mut Default::default(), 1).await;
        assert!(f.fake.lock().unwrap().prompts.is_empty());
        assert!(!f.host.restart_holds("w:1"));
        assert!(matches!(
            stage(&f),
            Some(crate::right::Stage::Due { tries: 0, .. })
        ));
    }

    #[tokio::test]
    async fn one_that_has_not_come_to_rest_for_half_an_hour_is_told_and_not_forced() {
        let (f, _repo) = bare(|f| f.status = "working".into()).await;
        let then = Utc::now() - chrono::Duration::minutes(31);
        f.host.right_move(AGENT, &crate::right::Move::Seen(then));
        passes(&f, &mut Default::default(), 2).await;
        assert!(f.fake.lock().unwrap().prompts.is_empty());
        let told = f.told("BLOCKED");
        assert_eq!(told.len(), 1, "{told:?}");
        assert!(told[0].text.contains("30 minutes"), "{told:?}");
    }

    #[tokio::test]
    async fn a_profile_that_now_starts_another_program_is_said_and_not_started() {
        let (f, repo) = bare(|_| {}).await;
        let toml = repo.path().join(".agent-fleet/fleet.toml");
        let text = std::fs::read_to_string(&toml).unwrap();
        std::fs::write(&toml, text.replace("\"claude\"", "\"codex\"")).unwrap();
        passes(&f, &mut Default::default(), 2).await;
        assert!(f.fake.lock().unwrap().prompts.is_empty());
        let told = f.told("BLOCKED");
        assert_eq!(told.len(), 1, "{told:?}");
        assert!(told[0].text.contains("now starts codex"), "{told:?}");
    }

    #[tokio::test]
    async fn no_more_than_three_are_between_exit_and_their_proof_at_once() {
        let (f, _repo) = bare(|f| {
            f.many = Some(Many::default());
            // Long enough for every one to be on its way at once.
            f.start_ms = 100;
        })
        .await;
        let data = f.host.cfg.data_dir.clone();
        let crate::starts::Read::Found(first) = crate::starts::read(&data, AGENT) else {
            panic!("no record");
        };
        // `a` sits in `w:1`; four more, each named after its pane.
        for n in 2..=5 {
            let (agent, pane) = (format!("agent:h/s/a{n}"), format!("w:{n}"));
            let settings = crate::tmpdir::dir(&agent)
                .unwrap()
                .join("fleet-settings.json");
            std::fs::create_dir_all(settings.parent().unwrap()).unwrap();
            std::fs::write(&settings, "{}").unwrap();
            let mut record = (*first).clone();
            record.agent = agent;
            record.args = Some(vec!["--settings".into(), settings.to_string_lossy().into()]);
            crate::starts::save(&data, &record);
            let row = json!({ "name": format!("a{n}"), "pane_id": pane, "agent": "claude",
                "agent_status": "idle", "agent_session": { "value": "s1" } });
            f.host.agent_up(&pane, &row).await;
        }
        passes(&f, &mut Default::default(), 1).await;
        let fake = f.fake.lock().unwrap();
        let many = fake.many.as_ref().unwrap();
        assert_eq!(many.started.len(), 5, "{:?}", many.started.keys());
        assert_eq!((many.most, many.between), (3, 0));
    }

    #[tokio::test]
    async fn after_the_exit_dialog_no_new_exit_is_typed_for_half_an_hour() {
        let (f, _repo) = bare(|f| {
            f.stays = true;
            f.below = "dialog-after-exit".into();
        })
        .await;
        let mut looked = Default::default();
        passes(&f, &mut looked, 3).await;
        let asked = |f: &Fx| f.fake.lock().unwrap().keys.len();
        assert_eq!(asked(&f), 1, "one /exit, one esc");
        let Some(crate::right::Stage::Due {
            tries: 0,
            not_before: Some(until),
            ..
        }) = stage(&f)
        else {
            panic!("{:?}", stage(&f));
        };
        assert!(until > Utc::now() + chrono::Duration::minutes(29));
        // The half hour over.
        if let Some(crate::right::Stage::Due { not_before, .. }) =
            f.host.restarts.lock().unwrap().right.get_mut(AGENT)
        {
            *not_before = Some(Utc::now());
        }
        passes(&f, &mut looked, 1).await;
        assert_eq!(asked(&f), 2);
    }

    #[tokio::test]
    async fn a_run_cut_before_exit_spends_no_try() {
        let (f, _repo) = bare(|f| f.status = "working".into()).await;
        f.host
            .right_move(AGENT, &crate::right::Move::Seen(Utc::now()));
        for n in 0..4 {
            let id = format!("cut{n}");
            f.host
                .right_move(AGENT, &crate::right::Move::Begin(id.clone(), Utc::now()));
            let run = Run {
                agent: AGENT.into(),
                by: AGENT.into(),
                project: "p".into(),
                pane: "w:1".into(),
                phase: Phase::Waiting,
                recover: String::new(),
                proof: None,
                right: true,
            };
            f.host.restarts.lock().unwrap().runs.insert(id, run);
            f.host.restarts_serve().await;
            assert!(matches!(
                stage(&f),
                Some(crate::right::Stage::Due { tries: 0, .. })
            ));
        }
    }

    #[tokio::test]
    async fn a_session_herdr_has_not_named_yet_is_said_only_on_a_second_look() {
        let (f, _repo) = bare(|f| f.session = None).await;
        let mut looked = Default::default();
        passes(&f, &mut looked, 1).await;
        assert!(f.told("BLOCKED").is_empty());
        passes(&f, &mut looked, 1).await;
        let told = f.told("BLOCKED");
        assert_eq!(told.len(), 1, "{told:?}");
        assert!(told[0].text.contains("herdr names none"), "{told:?}");
    }

    #[tokio::test]
    async fn a_profiles_own_settings_that_are_no_file_do_not_stop_it() {
        let (f, repo) = bare(|_| {}).await;
        let toml = repo.path().join(".agent-fleet/fleet.toml");
        let text = std::fs::read_to_string(&toml).unwrap();
        let args = "args = [\"--mcp-config\", \"rel/mcp.json\", \"--settings\", \"{}\"]";
        std::fs::write(&toml, text.replace("args = [\"--verbose\"]", args)).unwrap();
        passes(&f, &mut Default::default(), 2).await;
        assert_eq!(f.fake.lock().unwrap().starts.len(), 1);
    }

    /// #2227: a coordinator's chat has no arguments to read. It ends no pass for the agents
    /// after it, and the record of the coordinator before the move stays as it was.
    #[tokio::test]
    async fn a_coordinators_chat_is_passed_over_by_the_start_records() {
        const B: &str = "agent:h/s/b";
        const OLD: &str = "agent:h/s/coordinator";
        let settings = crate::tmpdir::dir(B).unwrap().join("fleet-settings.json");
        let other = vec!["--settings".to_string(), settings.to_string_lossy().into()];
        let f = fx(|f| {
            f.seated = true;
            f.args = settings_args();
            f.other_args = other;
        })
        .await;
        let row = |name: &str, pane: &str| {
            json!({ "name": name, "pane_id": pane, "agent": "claude",
                "agent_status": "idle", "agent_session": { "value": "s1" } })
        };
        f.host
            .agent_up("t3seat", &row("coordinator", "t3seat"))
            .await;
        f.host.agent_up("w:2", &row("b", "w:2")).await;
        let data = &f.host.cfg.data_dir;
        let found = |agent: &str| match crate::starts::read(data, agent) {
            crate::starts::Read::Found(r) => *r,
            other => panic!("{agent}: {other:?}"),
        };
        f.host.keep_starts(&mut Default::default()).await;
        let mut old = found(AGENT);
        assert_eq!(found(B).agent, B);
        old.agent = OLD.into();
        old.fleet_session = Some("before".into());
        crate::starts::save(data, &old);
        let record = data.join("starts").join("s").join("coordinator.json");
        let before = std::fs::read(&record).unwrap();

        f.host.keep_starts(&mut Default::default()).await;
        f.host.record_restart(OLD, "t3seat").await;
        assert_eq!(std::fs::read(&record).unwrap(), before, "byte for byte");
    }

    /// #2193: an update or a person asking to restart a taken chat gets a no, and no key of it
    /// reaches any pane.
    #[tokio::test]
    async fn a_taken_chat_is_not_restarted() {
        let f = fx(|f| f.chat = true).await;
        let row = json!({ "name": "mine", "pane_id": "t3chat-mine", "agent": "claude",
            "agent_status": "idle", "agent_session": { "value": "mcp:mine" } });
        f.host.agent_up("t3chat-mine", &row).await;
        let by = Actor {
            kind: ActorKind::Host,
            id: "host:h".into(),
        };
        let body = Known::RestartRequested(RestartRequested {
            agent: "agent:h/s/mine".into(),
            host: "h".into(),
            mcp: Vec::new(),
            widen: None,
            more: None,
        });
        let e = Envelope::new(by, "p", body).into_event();
        let id = e.id.clone();
        f.append(e);
        f.host.restarts_serve().await;
        let outcome = f.answer(&id).await.outcome;
        assert_eq!(outcome, crate::event::RestartOutcome::Refused);
        let fake = f.fake.lock().unwrap();
        assert!(fake.prompts.is_empty() && fake.keys.is_empty() && fake.starts.is_empty());
    }

    /// The record a spawn writes before its program says which session it runs, then the
    /// sighting of that session and the pass that proves it. No scan runs.
    async fn proved_on_sight(f: &Fx, proved: Option<&str>) -> Option<String> {
        spawned_into(f, "w:1");
        let data = &f.host.cfg.data_dir;
        let record = crate::starts::Record {
            agent: AGENT.into(),
            kind: "claude".into(),
            args: Some(settings_args()[2..4].to_vec()),
            origin: crate::starts::Origin::Fleet,
            fleet_session: proved.map(str::to_string),
            ..Default::default()
        };
        crate::starts::save(data, &record);
        let row = json!({ "name": "a", "pane_id": "w:1", "agent": "claude",
            "agent_status": "idle", "agent_session": { "value": "s1" } });
        f.host.agent_up("w:1", &row).await;
        f.host.prove_waiting(&mut Default::default()).await;
        match crate::starts::read(data, AGENT) {
            crate::starts::Read::Found(r) => r.fleet_session,
            other => panic!("{other:?}"),
        }
    }

    #[tokio::test]
    async fn a_session_is_proved_when_it_is_first_seen() {
        let f = fx(|f| f.args = settings_args()).await;
        assert_eq!(proved_on_sight(&f, None).await.as_deref(), Some("s1"));
    }

    /// The coordinator's rotation writes its record after the session was seen, and no bell.
    #[tokio::test]
    async fn a_record_written_after_the_sighting_is_proved_by_the_next_round() {
        let f = fx(|f| f.args = settings_args()).await;
        assert_eq!(proved_on_sight(&f, None).await.as_deref(), Some("s1"));
        let data = &f.host.cfg.data_dir;
        let found = || match crate::starts::read(data, AGENT) {
            crate::starts::Read::Found(r) => *r,
            other => panic!("{other:?}"),
        };
        let mut record = found();
        record.fleet_session = None;
        crate::starts::save(data, &record);
        f.host.queue_unproved();
        f.host.prove_waiting(&mut Default::default()).await;
        assert_eq!(found().fleet_session.as_deref(), Some("s1"));
    }

    #[tokio::test]
    async fn a_session_herdr_did_not_answer_for_is_proved_once_it_answers() {
        let f = fx(|f| f.args = settings_args()).await;
        f.fake.lock().unwrap().mute = true;
        assert_eq!(proved_on_sight(&f, None).await, None);
        f.fake.lock().unwrap().mute = false;
        f.host.queue_unproved();
        f.host.prove_waiting(&mut Default::default()).await;
        match crate::starts::read(&f.host.cfg.data_dir, AGENT) {
            crate::starts::Read::Found(r) => assert_eq!(r.fleet_session.as_deref(), Some("s1")),
            other => panic!("{other:?}"),
        }
    }

    #[tokio::test]
    async fn a_persons_own_program_under_the_name_never_becomes_the_proved_one() {
        let f = fx(|_| {}).await;
        assert_eq!(
            proved_on_sight(&f, Some("before")).await.as_deref(),
            Some("before")
        );
    }

    async fn kept_record(f: &Fx) -> crate::starts::Read {
        f.host.keep_starts(&mut Default::default()).await;
        crate::starts::read(&f.host.cfg.data_dir, AGENT)
    }

    #[tokio::test]
    async fn an_agent_already_up_with_the_fleets_settings_is_recorded_from_its_arguments() {
        let f = fx(|f| f.args = settings_args()).await;
        let crate::starts::Read::Found(r) = kept_record(&f).await else {
            panic!("no record");
        };
        assert_eq!(r.args, Some(settings_args()[2..4].to_vec()));
        assert_eq!(r.model.as_deref(), Some("opus"));
        assert_eq!(r.origin, crate::starts::Origin::Fleet);
        assert_eq!(r.fleet_session.as_deref(), Some("s1"));
        assert!(r.lost.is_empty());
    }

    #[tokio::test]
    async fn an_agent_already_up_that_runs_bare_gets_no_record_and_is_read_once() {
        let f = fx(|_| {}).await;
        spawned_into(&f, "w:1");
        let mut looked = Default::default();
        let gets = || f.fake.lock().unwrap().gets;
        let before = gets();
        f.host.keep_starts(&mut looked).await;
        let first = gets() - before;
        f.host.keep_starts(&mut looked).await;
        assert_eq!(
            gets() - before - first,
            1,
            "only its session is asked again"
        );
        assert!(first > 1);
        assert_eq!(
            crate::starts::read(&f.host.cfg.data_dir, AGENT),
            crate::starts::Read::Missing
        );
    }

    #[tokio::test]
    async fn a_lead_is_told_once_of_a_bare_agent_with_no_record_over_a_host_restart() {
        let f = fx(|_| {}).await;
        spawned_into(&f, "w:1");
        let told = || f.told("BLOCKED").len();
        f.host.keep_starts(&mut Default::default()).await;
        let first = told();
        assert!(first > 0, "nobody was told");
        // A host that started again knows from its file.
        f.host.keep_starts(&mut Default::default()).await;
        assert_eq!(told(), first);
        let data = &f.host.cfg.data_dir;
        let why = crate::starts::unrecorded(data, &f.host.view().unwrap().state, "h");
        assert_eq!(why.len(), 1, "doctor names it: {why:?}");
    }

    #[tokio::test]
    async fn a_record_of_an_unknown_source_is_completed_once_the_spawn_is_known() {
        let repo = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(repo.path().join(".agent-fleet")).unwrap();
        std::fs::write(repo.path().join(".agent-fleet/b.md"), "go").unwrap();
        std::fs::write(
            repo.path().join(".agent-fleet/fleet.toml"),
            "brief = \"b.md\"\n[profiles.p]\nkind = \"claude\"\nargs = [\"--model\", \"sonnet\"]\n\
             [[rules]]\nprofile = \"p\"\n",
        )
        .unwrap();
        let checkouts = [("o/r".to_string(), repo.path().to_path_buf())].into();
        let f = fx_in(|_| {}, checkouts).await;
        let data = f.host.cfg.data_dir.clone();
        let unknown = crate::starts::Record {
            agent: AGENT.into(),
            kind: "claude".into(),
            lost: vec!["--model".into(), "--odd".into()],
            origin: crate::starts::Origin::Fleet,
            ..Default::default()
        };
        crate::starts::save(&data, &unknown);
        let source = || match crate::starts::read(&data, AGENT) {
            crate::starts::Read::Found(r) => *r,
            other => panic!("{other:?}"),
        };
        f.host.keep_starts(&mut Default::default()).await;
        assert_eq!(
            source().source,
            crate::starts::Source::Unknown,
            "no spawn yet"
        );

        spawned_into(&f, "w:1");
        f.host.keep_starts(&mut Default::default()).await;
        let r = source();
        assert_eq!(
            r.source,
            crate::starts::Source::Profile {
                profile: "p".into(),
                repo: "o/r".into()
            }
        );
        assert_eq!(r.model.as_deref(), Some("sonnet"));
        assert_eq!(r.lost, ["--odd"]);
        assert!(r.env.contains_key("AGENT_FLEET_PROJECT"), "{:?}", r.env);
    }

    /// `agent` owns a task; `finished`: and has completed it.
    fn owns_a_task(f: &Fx, agent: &str, task: &str, finished: bool) {
        let by = || Actor {
            kind: ActorKind::Agent,
            id: agent.into(),
        };
        let mut events = vec![
            ("task.created", json!({ "title": "t" })),
            ("task.assigned", json!({ "agent": agent })),
        ];
        if finished {
            events.push(("task.state", json!({ "state": "completed" })));
        }
        for (kind, data) in events {
            let raw = json!({ "id": ulid::Ulid::new().to_string(), "v": 1, "ts": Utc::now(),
                "actor": by(), "project": "p", "task": task, "type": kind, "data": data });
            f.append(serde_json::from_value(raw).unwrap());
        }
    }

    /// The log says this host spawned `agent` an hour ago and it never came up.
    fn never_came_up(f: &Fx, agent: &str) {
        never_came_up_asked(f, agent, (ActorKind::Host, "host:h"));
    }

    /// As `never_came_up`, asked for by `asker`: an agent that asked is its lead.
    fn never_came_up_asked(f: &Fx, agent: &str, asker: (ActorKind, &str)) {
        let by = || Actor {
            kind: asker.0,
            id: asker.1.into(),
        };
        let request: SpawnRequested = serde_json::from_value(json!({
            "name": short(agent), "agent": agent, "host": "h", "session": "s", "repo": "o/r",
            "branch": "b", "profile": "p", "brief": "x", "why": "t"
        }))
        .unwrap();
        let mut asked = Envelope::new(by(), "p", Known::SpawnRequested(Box::new(request)));
        asked.ts = Utc::now() - chrono::Duration::hours(1);
        let id = asked.id.clone();
        let ts = asked.ts;
        f.append(asked.into_event());
        let answer = crate::event::SpawnResult {
            agent: agent.into(),
            ok: true,
            pane: Some("w:9".into()),
            worktree: None,
            error: None,
            branch: None,
            model: None,
        };
        let mut answered = Envelope::new(by(), "p", Known::SpawnResult(answer));
        answered.re = Some(id);
        answered.ts = ts;
        f.append(answered.into_event());
    }

    #[tokio::test]
    async fn an_agent_down_with_an_open_task_is_told_once_and_one_with_a_finished_task_not() {
        let f = fx(|_| {}).await;
        let (open, done) = ("agent:h/s/never", "agent:h/s/done");
        never_came_up(&f, open);
        never_came_up(&f, done);
        owns_a_task(&f, open, "task:p/1", false);
        owns_a_task(&f, done, "task:p/2", true);
        let state = f.host.view().unwrap().state.clone();
        assert!(!state.agents.remembers(open), "it never came up");
        let mut looked = Default::default();
        f.host.keep_starts(&mut looked).await;
        let first = f.told("BLOCKED");
        assert!(!first.is_empty(), "nobody was told");
        let named = |m: &MsgSent| m.text.contains(open) && !m.text.contains(done);
        assert!(first.iter().all(named), "{first:?}");
        // The next pass, and a host that started again.
        f.host.keep_starts(&mut looked).await;
        f.host.keep_starts(&mut Default::default()).await;
        assert_eq!(f.told("BLOCKED").len(), first.len());
    }

    #[tokio::test]
    async fn a_lead_is_told_once_where_the_list_of_the_told_cannot_be_written() {
        let f = fx(|_| {}).await;
        spawned_into(&f, "w:1");
        // A folder stands where the file goes.
        let list = f.host.cfg.data_dir.join("starts-told.json");
        std::fs::create_dir_all(list.join("x")).unwrap();
        let mut looked = Default::default();
        f.host.keep_starts(&mut looked).await;
        let first = f.told("BLOCKED").len();
        assert!(first > 0, "nobody was told");
        f.host.keep_starts(&mut looked).await;
        assert_eq!(f.told("BLOCKED").len(), first);
    }

    #[tokio::test]
    async fn a_healthy_agent_or_one_a_person_started_brings_no_message() {
        // With the fleet's settings it gets its record; with no spawn it is a person's.
        for spawned in [true, false] {
            let f = fx(|f| {
                if spawned {
                    f.args = settings_args();
                }
            })
            .await;
            if spawned {
                spawned_into(&f, "w:1");
            }
            f.host.keep_starts(&mut Default::default()).await;
            assert!(f.told("BLOCKED").is_empty(), "spawned {spawned}");
        }
    }

    #[tokio::test]
    async fn a_herdr_that_does_not_answer_ends_the_pass_at_the_first_call() {
        let f = fx(|_| {}).await;
        let second = json!({ "name": "b", "pane_id": "w:2", "agent": "claude",
            "agent_status": "idle", "agent_session": { "value": "s2" } });
        f.host.agent_up("w:2", &second).await;
        let before = {
            let mut fake = f.fake.lock().unwrap();
            fake.mute = true;
            fake.gets
        };
        f.host.keep_starts(&mut Default::default()).await;
        assert_eq!(f.fake.lock().unwrap().gets - before, 1);
    }

    #[tokio::test]
    async fn the_proved_session_follows_clear_and_no_program_without_the_settings() {
        let f = fx(|f| f.args = settings_args()).await;
        let proved = |read: crate::starts::Read| match read {
            crate::starts::Read::Found(r) => r.fleet_session,
            other => panic!("{other:?}"),
        };
        let runs = |args: Vec<String>, session: &str| {
            let mut fake = f.fake.lock().unwrap();
            fake.args = args;
            fake.session = Some(session.into());
        };
        let bare = |id: &str| vec!["--resume".to_string(), id.to_string()];
        assert_eq!(proved(kept_record(&f).await).as_deref(), Some("s1"));

        // `/clear` in the program the fleet runs.
        runs(settings_args(), "s2");
        assert_eq!(proved(kept_record(&f).await).as_deref(), Some("s2"));

        // A person's own session in the pane, under the agent's name.
        runs(bare("theirs"), "theirs");
        assert_eq!(proved(kept_record(&f).await).as_deref(), Some("s2"));

        // A bare resume, of the same id and then cleared.
        runs(bare("s2"), "s2");
        assert_eq!(proved(kept_record(&f).await).as_deref(), Some("s2"));
        runs(bare("s2"), "s3");
        assert_eq!(proved(kept_record(&f).await).as_deref(), Some("s2"));

        // Arguments that cannot be read leave it.
        runs(settings_args(), "s4");
        f.fake.lock().unwrap().argv = false;
        assert_eq!(proved(kept_record(&f).await).as_deref(), Some("s2"));
    }

    #[tokio::test]
    async fn where_herdr_names_no_session_the_statusline_of_the_panes_own_program_does() {
        // This process stands for the pane's program: it has a start to be set against.
        let own = std::process::id();
        let f = fx(|f| {
            f.args = settings_args();
            f.session = None;
            f.pid = own;
        })
        .await;
        let data = f.host.cfg.data_dir.clone();
        let names = |session: &str, program: u32| {
            let file = crate::context_snapshot::session_file(&data, AGENT);
            std::fs::create_dir_all(file.parent().unwrap()).unwrap();
            let body = json!({ "session": session, "program": program, "read_at": Utc::now() });
            std::fs::write(file, body.to_string()).unwrap();
        };
        let proved = |read: crate::starts::Read| match read {
            crate::starts::Read::Found(r) => r.fleet_session,
            other => panic!("{other:?}"),
        };
        // A `claude` under the agent's own names itself, not the pane's program.
        names("child", own + 1);
        assert_eq!(proved(kept_record(&f).await), None);
        names("A", own);
        assert_eq!(proved(kept_record(&f).await).as_deref(), Some("A"));
        // `/clear`, before any answer.
        names("B", own);
        assert_eq!(proved(kept_record(&f).await).as_deref(), Some("B"));
        // What the status line proved is the last session seen under the name too, also when
        // the record named it already: a return is refused while the two differ.
        let last = || {
            f.host
                .sessions
                .lock()
                .unwrap()
                .get(AGENT)
                .map(|s| s.id.clone())
        };
        assert_eq!(last().as_deref(), Some("B"));
        f.host.remember_session(AGENT, "claude", "old");
        kept_record(&f).await;
        assert_eq!(last().as_deref(), Some("B"));
        // herdr's own word wins whenever there is one.
        f.fake.lock().unwrap().session = Some("H".into());
        assert_eq!(proved(kept_record(&f).await).as_deref(), Some("H"));
    }

    #[tokio::test]
    async fn a_restart_is_a_start_and_is_recorded() {
        let args = settings_args();
        let file = Path::new(&args[3]);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(file, "{}").unwrap();
        let f = fx(|f| f.args = args.clone()).await;
        let data = f.host.cfg.data_dir.clone();
        let old = crate::starts::Record {
            agent: AGENT.into(),
            kind: "claude".into(),
            origin: crate::starts::Origin::Fleet,
            ..Default::default()
        };
        crate::starts::save(&data, &old);
        let done = f.restart().await;
        assert_eq!(done.outcome, RestartOutcome::Restarted, "{}", done.text);
        let crate::starts::Read::Found(r) = crate::starts::read(&data, AGENT) else {
            panic!("no record");
        };
        assert!(r.at.is_some());
    }

    #[tokio::test]
    async fn a_restart_resumes_the_session_in_the_pane_with_no_down_or_alarm() {
        let f = fx(|f| f.start_ms = 100).await;
        let session = f
            .host
            .view()
            .unwrap()
            .state
            .agents
            .get(AGENT)
            .unwrap()
            .session
            .clone();
        let id = f.ask();
        f.host.restarts_serve().await;
        while f.fake.lock().unwrap().starts.is_empty() && !f.host.restart_holds("w:1") {
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
        // herdr's list shows the shell while the restart holds the pane.
        f.host.inventory().await.unwrap();
        let r = f.answer(&id).await;
        assert_eq!(r.outcome, RestartOutcome::Restarted, "{}", r.text);
        let fake = f.fake.lock().unwrap();
        assert_eq!(fake.prompts, ["/exit"]);
        assert_eq!(fake.starts[0]["name"], "a");
        assert_eq!(fake.starts[0]["pane_id"], "w:1");
        assert_eq!(
            fake.starts[0]["args"],
            json!(["--resume", "s1", "--model", "opus"])
        );
        drop(fake);
        assert_eq!(f.downs(), 0);
        assert!(f.told("BLOCKED").is_empty());
        let view = f.host.view().unwrap();
        assert_eq!(view.state.agents.get(AGENT).unwrap().session, session);
        assert!(!f.host.restart_holds("w:1"));
    }

    /// The codex it runs as may be another version by now, which would skip the guard: it is
    /// asked before `/exit`. One from before the guard has none to ask about.
    #[tokio::test]
    async fn a_codex_that_would_skip_its_guard_is_not_restarted() {
        let guard = crate::program::codex_guard_args();
        let none = json!({ "id": 2, "result": { "data": [] } });
        for (args, said, done) in [
            (guard.clone(), None, true),
            (
                guard
                    .iter()
                    .cloned()
                    .chain(["--no-daemon".into()])
                    .collect(),
                None,
                true,
            ),
            (guard, Some(none.clone()), false),
            (
                vec!["--model".to_string(), "x".to_string()],
                Some(none),
                true,
            ),
        ] {
            crate::program::codex_stand_in(said);
            let f = fx(|f| {
                f.kind = "codex".into();
                f.args = args.clone();
            })
            .await;
            let r = f.restart().await;
            let fake = f.fake.lock().unwrap();
            if done {
                assert_eq!(r.outcome, RestartOutcome::Restarted, "{}", r.text);
                // One from before the switch gets it now; one with no guard stays as it was.
                let started = args_of(&fake.starts[0])[2..].to_vec();
                let mut want = args.clone();
                if args.len() == 4 {
                    want.push("--no-daemon".into());
                }
                assert_eq!(started, want);
            } else {
                assert_eq!(r.outcome, RestartOutcome::Refused, "{}", r.text);
                assert!(
                    r.text.contains("does not run the fleet's guard"),
                    "{}",
                    r.text
                );
                assert!(fake.prompts.is_empty() && fake.starts.is_empty());
            }
        }
    }

    #[test]
    fn an_environment_that_is_empty_was_not_read() {
        let vars = ["CODEX_HOME", "HOME"];
        for none in [&b""[..], b"\0\0", b"CODEX_HOME=/x\0"] {
            assert_eq!(told_by(&variables(none), &vars), None);
        }
        let told = told_by(&variables(b"HOME=/h\0PATH=/a\0"), &vars).unwrap();
        assert_eq!(told["HOME"].as_deref(), Some("/h"));
        assert_eq!(
            told["CODEX_HOME"], None,
            "taken out, not left to the host's own"
        );
    }

    #[test]
    fn a_process_s_variables_are_read_whole() {
        let got = variables(b"PATH=/a:/b\0CODEX_HOME=/x=y\0odd\0");
        let want = [("PATH", "/a:/b"), ("CODEX_HOME", "/x=y")];
        assert_eq!(got, want.map(|(k, v)| (k.into(), v.into())).into());
    }

    /// #1271: a lean claude runs without herdr's session hook, so herdr never names its session;
    /// the statusline's snapshot does.
    #[tokio::test]
    async fn an_agent_herdr_has_no_session_of_resumes_the_one_its_statusline_names() {
        let snap = |f: &Fx, session: &str, min: i64| {
            let dir = f.host.cfg.data_dir.join("claude-context");
            std::fs::create_dir_all(&dir).unwrap();
            let input = json!({ "session_id": session,
                "context_window": { "current_usage": { "input_tokens": 5 } } });
            crate::rotate::store_context(&f.host.cfg.data_dir, AGENT, &input);
            let file = std::fs::read_dir(&dir)
                .unwrap()
                .next()
                .unwrap()
                .unwrap()
                .path();
            let mut v: Value =
                serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
            v["read_at"] = json!(Utc::now() + chrono::Duration::minutes(min));
            std::fs::write(&file, v.to_string()).unwrap();
        };
        let f = fx(|f| f.session = None).await;
        snap(&f, "s9", 0);
        let r = f.restart().await;
        assert_eq!(r.outcome, RestartOutcome::Restarted, "{}", r.text);
        let start = f.fake.lock().unwrap().starts[0].clone();
        assert_eq!(args_of(&start), ["--resume", "s9", "--model", "opus"]);

        // Written before this agent came up: an earlier life's.
        let f = fx(|f| f.session = None).await;
        snap(&f, "s9", -1);
        let r = f.restart().await;
        assert_eq!(r.outcome, RestartOutcome::Refused, "{}", r.text);
        assert!(r.text.contains("no session id"), "{}", r.text);
    }

    /// #2894: the shape is read before anything writes it, and nothing is restarted for it.
    #[tokio::test]
    async fn a_request_to_widen_is_refused_and_the_old_shape_still_reads() {
        let f = fx(|_| {}).await;
        let old: RestartRequested =
            serde_json::from_value(json!({ "agent": AGENT, "host": "h" })).unwrap();
        assert_eq!(old.widen, None);
        let widen = Some(crate::event::Widen {
            from: "none".into(),
            to: "--permission-mode auto".into(),
        });
        let body = Known::RestartRequested(RestartRequested { widen, ..old });
        let by = Actor {
            kind: ActorKind::Host,
            id: "host:h".into(),
        };
        let e = Envelope::new(by, "p", body).into_event();
        let id = e.id.clone();
        f.append(e);
        f.host.restarts_serve().await;
        let got = f.answer(&id).await;
        assert_eq!(got.outcome, RestartOutcome::Refused, "{}", got.text);
        assert!(got.text.contains("does not widen"), "{}", got.text);
        assert!(f.fake.lock().unwrap().prompts.is_empty());
    }

    /// #3377: a request to give a folder or to take a tool back is refused by a host that cannot,
    /// before anything is typed.
    #[tokio::test]
    async fn a_request_for_more_is_refused_and_nothing_is_typed() {
        let f = fx(|_| {}).await;
        let asked: RestartRequested = serde_json::from_value(json!({ "agent": AGENT, "host": "h",
            "more": { "folders": ["/d/pictures"], "drop_servers": ["db"] } }))
        .unwrap();
        let by = Actor {
            kind: ActorKind::Host,
            id: "host:h".into(),
        };
        let e = Envelope::new(by, "p", Known::RestartRequested(asked)).into_event();
        let id = e.id.clone();
        f.append(e);
        f.host.restarts_serve().await;
        let got = f.answer(&id).await;
        assert_eq!(got.outcome, RestartOutcome::Refused, "{}", got.text);
        assert!(got.text.contains("gives no folder"), "{}", got.text);
        assert!(f.fake.lock().unwrap().prompts.is_empty());
    }

    #[tokio::test]
    async fn a_restart_writes_the_status_line_and_the_guard_afresh() {
        let home = crate::tmpdir::base().unwrap();
        std::fs::create_dir_all(home.join(".claude")).unwrap();
        std::fs::write(
            home.join(".claude/settings.json"),
            json!({ "statusLine": { "type": "command", "command": "new-line" } }).to_string(),
        )
        .unwrap();
        let file = crate::tmpdir::dir(AGENT)
            .unwrap()
            .join("fleet-settings.json");
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        let had = json!({
            "statusLine": { "type": "command", "command": "old" },
            "claudeMdExcludes": [home.join(".claude/CLAUDE.md"), home.join("CLAUDE.md")],
            "env": { "K": "v" },
            "hooks": crate::lean::hooks("agent-fleet"),
        });
        std::fs::write(&file, had.to_string()).unwrap();
        let args = vec!["--settings".to_string(), file.to_string_lossy().into()];
        let f = fx(|f| f.args = args).await;
        let r = f.restart().await;
        assert_eq!(r.outcome, RestartOutcome::Restarted, "{}", r.text);
        let got: Value = serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
        assert!(
            got["statusLine"]["command"]
                .as_str()
                .unwrap()
                .ends_with("--line -- /bin/sh -c new-line"),
            "{got}"
        );
        assert_eq!(got["env"], had["env"], "only these two");
        let entry = &got["hooks"]["PreToolUse"][0];
        let named = crate::lean::guard::named_in(&got).unwrap();
        assert_eq!(*entry, crate::lean::guard::entry(&named));
        assert_eq!(got["hooks"]["Stop"], had["hooks"]["Stop"]);

        // Nor when the file cannot be written.
        let before = std::fs::read(&file).unwrap();
        let tmp = file.with_extension("json.tmp");
        std::fs::create_dir(&tmp).unwrap();
        let args = vec!["--settings".to_string(), file.to_string_lossy().into()];
        let f = fx(|f| f.args = args).await;
        let r = f.restart().await;
        assert_eq!(r.outcome, RestartOutcome::Refused, "{}", r.text);
        assert!(r.text.contains("the guard's entry"), "{}", r.text);
        assert!(f.fake.lock().unwrap().prompts.is_empty());
        assert_eq!(std::fs::read(&file).unwrap(), before);
        std::fs::remove_dir(&tmp).unwrap();

        // With no guard to be found nothing is closed, and the file stays.
        std::fs::create_dir(home.join("no-guard")).unwrap();
        let before = std::fs::read(&file).unwrap();
        let args = vec!["--settings".to_string(), file.to_string_lossy().into()];
        let f = fx(|f| f.args = args).await;
        let r = f.restart().await;
        assert_eq!(r.outcome, RestartOutcome::Refused, "{}", r.text);
        assert!(r.text.contains("the fleet's guard is not at"), "{}", r.text);
        assert!(f.fake.lock().unwrap().prompts.is_empty());
        assert_eq!(std::fs::read(&file).unwrap(), before);
    }

    #[tokio::test]
    async fn a_restart_adds_the_named_mcp_servers_or_leaves_the_agent_as_it_was() {
        let repo = tempfile::tempdir().unwrap();
        std::fs::create_dir(repo.path().join(".agent-fleet")).unwrap();
        std::fs::write(
            repo.path().join(".agent-fleet/fleet.toml"),
            "brief = \"b.md\"\n[profiles.p]\nkind = \"claude\"\n[[rules]]\nprofile = \"p\"\n",
        )
        .unwrap();
        let home = crate::tmpdir::base().unwrap();
        let file = crate::tmpdir::dir(AGENT).unwrap().join("mcp.json");
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        let had = json!({ "mcpServers": { "chrome": { "command": "c" } } });
        std::fs::write(&file, had.to_string()).unwrap();
        std::fs::write(
            home.join(".claude.json"),
            json!({ "projects": { repo.path().to_string_lossy(): {
                "mcpServers": { "db": { "command": "d" } } } } })
            .to_string(),
        )
        .unwrap();
        let read =
            || -> Value { serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap() };
        let own = ["--mcp-config".to_string(), file.to_string_lossy().into()];
        let run = async |args: Vec<String>, names: &[&str]| {
            let checkouts = [("o/r".to_string(), repo.path().to_path_buf())].into();
            let f = fx_in(|f| f.args = args, checkouts).await;
            let mut req = crate::spawn::tests::req(None);
            req.agent = AGENT.into();
            req.host = "h".into();
            req.profile = "p".into();
            req.repo = "o/r".into();
            let by = Actor {
                kind: ActorKind::Host,
                id: "host:h".into(),
            };
            f.append(Envelope::new(by, "p", Known::SpawnRequested(Box::new(req))).into_event());
            let id = f.ask_mcp(names);
            f.host.restarts_serve().await;
            (f.answer(&id).await, f)
        };
        let (r, f) = run(own.to_vec(), &["nope"]).await;
        assert_eq!(r.outcome, RestartOutcome::Refused, "{}", r.text);
        assert!(r.text.contains("`nope`"), "{}", r.text);
        assert!(f.fake.lock().unwrap().prompts.is_empty());
        assert_eq!(read(), had);
        // Another mcp.json than the fleet's is never rewritten.
        let (r, _f) = run(vec!["--model".into(), "opus".into()], &["db"]).await;
        assert_eq!(r.outcome, RestartOutcome::Refused, "{}", r.text);
        assert!(r.text.contains("mcp.json"), "{}", r.text);

        let (r, f) = run(own.to_vec(), &["db"]).await;
        assert_eq!(r.outcome, RestartOutcome::Restarted, "{}", r.text);
        assert_eq!(
            read()["mcpServers"],
            json!({ "chrome": { "command": "c" }, "db": { "command": "d" } })
        );
        let start = f.fake.lock().unwrap().starts[0].clone();
        assert_eq!(args_of(&start)[2..], own);

        // A plain restart adds what the profile names by now, and needs no fleet.toml to go on.
        let toml = repo.path().join(".agent-fleet/fleet.toml");
        let text = std::fs::read_to_string(&toml).unwrap();
        for (now, want) in [
            (
                text.replace("\"claude\"\n", "\"claude\"\nmcp = [\"db\"]\n"),
                2,
            ),
            ("broken".into(), 1),
        ] {
            std::fs::write(&file, had.to_string()).unwrap();
            std::fs::write(&toml, now).unwrap();
            let (r, _f) = run(own.to_vec(), &[]).await;
            assert_eq!(r.outcome, RestartOutcome::Restarted, "{}", r.text);
            assert_eq!(read()["mcpServers"].as_object().unwrap().len(), want);
        }
        std::fs::remove_dir_all(&home).unwrap();
    }

    #[tokio::test]
    async fn every_refusal_says_why_and_types_nothing() {
        type Change = fn(&mut Fake);
        let cases: [(Change, &str); 9] = [
            (|f| f.kind = "devin".into(), "cannot be resumed"),
            (|f| f.session = None, "no session id"),
            (|f| f.argv = false, "was started"),
            (|f| f.cwd = "/no/such/tree".into(), "no longer exists"),
            (|f| f.typed = "half a thought".into(), "unsent draft"),
            (|f| f.dialog = true, "not on the screen"),
            (
                |f| f.below = "  ⏵⏵ auto mode on · 1 shell still running".into(),
                "background shell",
            ),
            (|f| f.status = "working".into(), "still working"),
            (|f| f.status = "blocked".into(), "still blocked"),
        ];
        for (change, why) in cases {
            let f = fx(change).await;
            let r = f.restart().await;
            assert_eq!(r.outcome, RestartOutcome::Refused, "{why}: {}", r.text);
            assert!(r.text.contains(why), "{why}: {}", r.text);
            let fake = f.fake.lock().unwrap();
            assert!(fake.prompts.is_empty() && fake.starts.is_empty(), "{why}");
        }
    }

    /// #2822: `/exit` is typed into a box the left-over of a terminal's answer was taken out of.
    #[tokio::test]
    async fn a_restart_takes_the_left_over_of_a_terminals_answer_out_first() {
        let f = fx(|f| f.typed = "9;3R".into()).await;
        let r = f.restart().await;
        assert_eq!(r.outcome, RestartOutcome::Restarted, "{}", r.text);
        let fake = f.fake.lock().unwrap();
        assert_eq!(fake.typed, "");
        assert_eq!(fake.keys, [json!(vec!["backspace"; 4])]);
    }

    #[tokio::test]
    async fn only_an_exit_herdr_did_not_take_refuses() {
        let f = fx(|f| f.exit_unanswered = true).await;
        let r = f.restart().await;
        assert_eq!(r.outcome, RestartOutcome::Restarted, "{}", r.text);
        assert_eq!(f.fake.lock().unwrap().starts.len(), 1);

        let f = fx(|f| f.exit_refused = true).await;
        let r = f.restart().await;
        assert_eq!(r.outcome, RestartOutcome::Refused, "{}", r.text);
        assert!(r.text.contains("did not take /exit"), "{}", r.text);
        assert!(f.fake.lock().unwrap().starts.is_empty());
    }

    #[tokio::test]
    async fn an_exit_dialog_gets_esc_and_the_agent_stays() {
        let f = fx(|f| {
            f.stays = true;
            f.below = "dialog-after-exit".into();
        })
        .await;
        let r = f.restart().await;
        assert_eq!(r.outcome, RestartOutcome::Refused, "{}", r.text);
        assert!(r.text.contains("background work"), "{}", r.text);
        assert_eq!(f.fake.lock().unwrap().keys, [json!(["esc"])]);
        assert_eq!(f.downs(), 0);
    }

    #[tokio::test]
    async fn an_agent_that_does_not_come_back_is_reported_with_the_command() {
        type Change = fn(&mut Fake);
        let cases: [(Change, &str, usize); 3] = [
            (|f| f.start_fails = true, "did not start", 1),
            (
                |f| f.comes_back_as = Some("s2".into()),
                "another session",
                0,
            ),
            (|f| f.stays = true, "did not leave", 0),
        ];
        for (change, why, downs) in cases {
            let f = fx(change).await;
            let r = f.restart().await;
            assert_eq!(r.outcome, RestartOutcome::Failed, "{why}: {}", r.text);
            assert!(r.text.contains(why), "{why}: {}", r.text);
            let told = f.told("BLOCKED");
            assert_eq!(told.len(), 1, "{why}: {told:?}");
            // Only an empty pane takes the command.
            let start = "herdr agent start a --kind claude --pane w:1 -- --resume s1";
            let empty = why == "did not start";
            assert_eq!(told[0].text.contains(start), empty, "{}", told[0].text);
            assert_eq!(f.downs(), downs, "{why}");
            assert!(!f.host.restart_holds("w:1"));
        }
    }

    /// #3292: herdr hears of a resumed codex only after its next turn.
    #[tokio::test]
    async fn a_codex_back_with_its_own_resume_at_its_prompt_needs_no_word_of_herdr() {
        type Change = fn(&mut Fake);
        let cases: [(Change, Option<&str>); 7] = [
            (|_| {}, None),
            (
                |f| f.runs_as = Some(Vec::new()),
                Some("a session herdr reports"),
            ),
            (|f| f.shows = "starting\n".into(), Some("a dialog?")),
            (|f| f.shows = "› half a line\n\n".into(), Some("a dialog?")),
            (
                |f| f.shows = crate::spawn::tests::HOOKS_DIALOG.into(),
                Some("a dialog?"),
            ),
            (
                |f| f.runs_as = Some(vec!["resume".into(), "s2".into()]),
                Some("a session herdr reports"),
            ),
            (
                |f| {
                    f.unnamed = false;
                    f.comes_back_as = Some("s2".into());
                },
                Some("another session"),
            ),
        ];
        let codex = |f: &mut Fake| {
            f.kind = "codex".into();
            f.args = vec!["--model".into(), "x".into()];
            f.unnamed = true;
        };
        crate::program::codex_stand_in(None);
        let check = async |f: Fx, why: Option<&str>| {
            let r = f.restart().await;
            let Some(why) = why else {
                assert_eq!(r.outcome, RestartOutcome::Restarted, "{}", r.text);
                assert!(r.text.contains("the program's own arguments"), "{}", r.text);
                assert!(f.told("BLOCKED").is_empty());
                return;
            };
            assert_ne!(r.outcome, RestartOutcome::Restarted, "{why}: {}", r.text);
            assert!(r.text.contains(why), "{why}: {}", r.text);
            assert_eq!(f.downs(), 0, "{why}");
        };
        for (change, why) in cases {
            let f = fx(|f| {
                codex(f);
                change(f);
            });
            check(f.await, why).await;
        }
    }

    /// Every other program is proved by herdr's word, as before.
    #[tokio::test]
    async fn a_claude_herdr_names_no_session_of_is_not_back() {
        let f = fx(|f| f.unnamed = true).await;
        let r = f.restart().await;
        assert_eq!(r.outcome, RestartOutcome::Failed, "{}", r.text);
        assert!(
            r.text.contains("with a session herdr reports"),
            "{}",
            r.text
        );
    }

    /// The command begins with a line for a shell: a program would take it as its prompt.
    #[tokio::test]
    async fn the_way_back_is_told_only_for_a_pane_whose_shell_stands_alone() {
        type Change = fn(&mut Fake);
        let cases: [(Change, &str); 3] = [
            (|f| f.unnamed = true, "a program runs in w:1"),
            (
                |f| f.no_info = true,
                "it cannot be told whether a program runs in w:1",
            ),
            (|f| f.start_fails = true, "Recover it with: herdr pane run"),
        ];
        for (change, says) in cases {
            let f = fx(|f| {
                f.unnamed = true;
                change(f);
            })
            .await;
            let r = f.restart().await;
            assert_eq!(r.outcome, RestartOutcome::Failed, "{}", r.text);
            let told = f.told("BLOCKED");
            assert_eq!(told.len(), 1, "{told:?}");
            for text in [&r.text, &told[0].text] {
                assert!(text.contains(says), "{says}: {text}");
                let way = text.contains("herdr pane run") || text.contains("Recover it with");
                assert_eq!(way, says.starts_with("Recover"), "{text}");
            }
        }
    }

    #[tokio::test]
    async fn a_name_the_pane_itself_still_holds_is_retried() {
        let f = fx(|f| f.taken = 2).await;
        let r = f.restart().await;
        assert_eq!(r.outcome, RestartOutcome::Restarted, "{}", r.text);
        assert_eq!(f.fake.lock().unwrap().starts.len(), 3);

        // Up by the time of the retry: not started a second time.
        let f = fx(|f| {
            f.taken = 1;
            f.up_later = true;
        })
        .await;
        let r = f.restart().await;
        assert_eq!(r.outcome, RestartOutcome::Restarted, "{}", r.text);
        assert_eq!(f.fake.lock().unwrap().starts.len(), 1);
    }

    #[tokio::test]
    async fn a_name_held_past_the_bound_or_elsewhere_fails() {
        let f = fx(|f| f.taken = u32::MAX).await;
        let r = f.restart().await;
        assert_eq!(r.outcome, RestartOutcome::Failed, "{}", r.text);
        assert!(r.text.contains("agent_name_taken"), "{}", r.text);
        assert!(r.text.contains("herdr agent start a "), "{}", r.text);
        assert!(f.fake.lock().unwrap().starts.len() > 1);

        for holder in [vec!["w:2"], vec!["w:10"], vec!["w:1", "w:2"], vec![]] {
            let f = fx(|f| {
                f.taken = u32::MAX;
                f.holder = holder.clone();
            })
            .await;
            let r = f.restart().await;
            assert_eq!(r.outcome, RestartOutcome::Failed, "{holder:?}: {}", r.text);
            assert_eq!(f.fake.lock().unwrap().starts.len(), 1, "{holder:?}");
        }
    }

    #[tokio::test]
    async fn the_recovery_line_reaches_herdr_with_its_quoting() {
        let f = fx(|f| {
            f.start_fails = true;
            f.cwd.push_str("/it's a tree");
            std::fs::create_dir(&f.cwd).unwrap();
        })
        .await;
        let cwd = f.fake.lock().unwrap().cwd.clone();
        let r = f.restart().await;
        let (_, line) = r.text.split_once("Recover it with: ").unwrap();
        // Run by a shell, each `herdr` prints its arguments; the pane then runs its one.
        let script = format!(
            "herdr() {{ if [ \"$1\" = pane ]; then eval \"$4\" && pwd; else printf '%s\\n' \"$@\"; fi; }}\n{line}"
        );
        let out = std::process::Command::new("sh")
            .args(["-c", &script])
            .output()
            .unwrap();
        assert_eq!(
            String::from_utf8_lossy(&out.stdout),
            format!(
                "{cwd}\nagent\nstart\na\n--kind\nclaude\n--pane\nw:1\n--\n--resume\ns1\n--model\nopus\n"
            ),
            "{line}"
        );
    }

    #[tokio::test]
    async fn a_doorbell_during_the_restart_rings_after_it() {
        let f = fx(|f| f.start_ms = 100).await;
        let delivery = tokio::spawn(f.host.clone().delivery_loop());
        let id = f.ask();
        f.host.restarts_serve().await;
        while !f.host.restart_holds("w:1") {
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
        let tell = crate::host::tests::tell("ASK").into_event();
        let msg = tell.id.clone();
        f.append(tell);
        f.host.wake.notify_one();
        // #1249: wait for `/exit` rather than assume it within a fixed time; then give the
        // doorbell a moment to (wrongly) follow it while the restart still holds the pane.
        for _ in 0..400 {
            if !f.fake.lock().unwrap().prompts.is_empty() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        tokio::time::sleep(Duration::from_millis(30)).await;
        // Prompts first: a hold still on after the copy was on while it was taken.
        let prompts = f.fake.lock().unwrap().prompts.clone();
        let held = f.host.restart_holds("w:1");
        assert_eq!(
            prompts.first().map(String::as_str),
            Some("/exit"),
            "{prompts:?}"
        );
        if held {
            assert_eq!(prompts, ["/exit"], "nothing into the shell");
        }
        assert_eq!(f.answer(&id).await.outcome, RestartOutcome::Restarted);
        for _ in 0..400 {
            if f.fake.lock().unwrap().prompts.len() > 1 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        let prompts = f.fake.lock().unwrap().prompts.clone();
        assert!(
            prompts.len() == 2 && prompts[1].contains(&msg),
            "{prompts:?}"
        );
        delivery.abort();
    }

    #[tokio::test]
    async fn a_restart_cut_off_by_a_host_restart_is_answered_failed() {
        let f = fx(|_| {}).await;
        let id = f.ask();
        let run = Run {
            agent: AGENT.into(),
            by: "host:h".into(),
            project: "p".into(),
            pane: "w:1".into(),
            phase: Phase::AtShell,
            recover: "the command".into(),
            proof: None,
            right: false,
        };
        f.host.restarts.lock().unwrap().runs.insert(id.clone(), run);
        f.host.restarts.lock().unwrap().save(&f.host.cfg.data_dir);
        let loaded = Runs::load(&f.host.cfg.data_dir);
        assert_eq!(loaded.runs[&id].phase, Phase::AtShell);
        f.fake.lock().unwrap().running = false;
        f.host.restarts_serve().await;
        let r = f.answer(&id).await;
        assert_eq!(r.outcome, RestartOutcome::Failed);
        assert!(r.text.contains("the command"), "{}", r.text);
    }
}
