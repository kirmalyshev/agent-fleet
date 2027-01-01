//! `agent-fleet setup` and `setup --remove` (#1899): each step looks first, does only what is not
//! done, and is proven before the next one starts. Nothing is installed or signed in.

use std::collections::BTreeMap;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::time::Duration;

use anyhow::{Context, Result, bail};
use chrono::{DateTime, Utc};
use serde_json::{Value, json};

use super::chat::{self, Offer};
use super::closing;
use super::elsewhere;
mod migrate;
mod moved_hub;

use super::last_words;
use super::made::{
    Made, MadePane, Now, Proven, Role, SLOW, Stands, close, ended_since, note_host_ended, read,
    reusable, stands, tmux_server,
};
use super::merge_mode;
use super::proof;
use super::run::{self, Agreed, Journal, Step};
use super::shift::At;
use super::still;
use super::stop::{self, Halt};
use super::units::{self, Unit};
use super::{
    ASK_LIMIT, Found, Line, board, fix, fyi, good, local, named, note, patience, pending, service,
    session, skill,
};
use crate::cli::ctx::{Ctx, open_board, other_instances, read_token};
use crate::cli::remote_board;
use crate::client::{DEFAULT_INSTANCE, HubSays, in_fleet};
use crate::cmdline::sh_quote;
use crate::event::{Body, Known};
use crate::fleet_config::FleetConfig;
use crate::fleet_config::{self, MuxKind, host_lock_stays_free, host_runs};
use crate::mux::{self, Mux, herdr_call};
use crate::platform::UserServices;
use crate::program::Program;
use crate::program::start::{Coordinator, Fit, claude_setup, coordinates};
use crate::seat::{At as SeatAt, Read, Seat};
use crate::state::{Spawn, State};
use crate::store::Store;
use crate::{agent_id, forge, kill, lean, orphanpr, queued, rotate, setup, since, spawn};

/// What a person gives on the command line in place of an answer.
#[derive(Default)]
pub(crate) struct Answers {
    pub repo: Option<String>,
    pub checkout: Option<PathBuf>,
    pub no_forge: bool,
    /// `gitlab`, `onedev` or `none`, for an `origin` that is not on GitHub.
    pub forge: Option<String>,
    pub url: Option<String>,
    pub required_jobs: Vec<String>,
    pub program: Option<String>,
    pub session: Option<String>,
    pub port: Option<u16>,
    pub agreed: Vec<Agreed>,
    /// Who says yes to a merge: a word of `merge_mode`.
    pub merges: Option<String>,
    pub service: bool,
    /// Move the hub and the host back into panes.
    pub no_service: bool,
    /// Run the last test, with the yes of a run before; `again` also on a fleet that passed.
    pub test: bool,
    pub again: bool,
}

const HUB_PORT: u16 = 7710;
const HUB_WAIT: Duration = Duration::from_secs(60);
/// A host reports when it starts and then every minute.
const REPORT_WAIT: Duration = Duration::from_secs(100);
const ROLE_WAIT: Duration = Duration::from_secs(90);
/// Longer for a person who may first have to answer the program's own question.
const ROLE_WAIT_PERSON: Duration = Duration::from_secs(300);
const PROGRAM_WAIT: Duration = Duration::from_secs(20);
/// [`ROLE_WAIT`], or the shorter wait a test sets.
fn role_wait() -> Duration {
    let set = std::env::var("AGENT_FLEET_TEST_ROLE_WAIT_S").ok();
    let set = set.and_then(|s| s.parse().ok());
    set.map_or_else(|| patience(ROLE_WAIT), Duration::from_secs)
}

/// The wait of one that left the queue: [`role_wait`], or a test's own, so that a test can keep
/// the first wait short and give the start all the time a slow machine needs.
fn left_queue_wait() -> Duration {
    let set = std::env::var("AGENT_FLEET_TEST_LEFT_QUEUE_WAIT_S").ok();
    let set = set.and_then(|s| s.parse().ok());
    set.map_or_else(role_wait, Duration::from_secs)
}

/// One `host.health` interval and a little: a host that runs has reported within it.
fn report_gap() -> Duration {
    let every = crate::stats::health_every();
    every + every / 4
}
/// How long `setup` looks for the host's report of a repository before it says that it waits: the
/// first report of a host that starts names none, and the full one follows 5 s later. Part of
/// [`REPORT_WAIT`]. A test sets its own, so that it does not hang on the clock.
fn report_look() -> Duration {
    let set = std::env::var("AGENT_FLEET_TEST_REPORT_LOOK_S").ok();
    let set = set.and_then(|s| s.parse().ok());
    Duration::from_secs(set.unwrap_or(10)).min(patience(REPORT_WAIT))
}
/// How long the host gets to start the coordinator; `spawn` itself waits for as long as its
/// request lives, a quarter of an hour.
const SPAWN_WAIT: Duration = Duration::from_secs(180);
const POLL: Duration = Duration::from_millis(500);

pub(super) fn say(line: Line) {
    print!("{}", line.render(colour()));
    let _ = std::io::stdout().flush();
}

fn colour() -> bool {
    use std::io::IsTerminal;
    std::io::stdout().is_terminal()
}

/// Whether this run has asked its person anything since it said the lines of [`chat::CLEANS`].
static ASKED: AtomicBool = AtomicBool::new(false);

fn ask(question: &str, default: &str) -> Result<String> {
    ASKED.store(true, Relaxed);
    print!("{question} [{default}]: ");
    std::io::stdout().flush()?;
    let mut said = String::new();
    std::io::stdin().read_line(&mut said)?;
    let said = said.trim();
    Ok(if said.is_empty() { default } else { said }.to_string())
}

pub(super) async fn until<T>(
    limit: Duration,
    mut look: impl AsyncFnMut() -> Option<T>,
) -> Option<T> {
    let end = tokio::time::Instant::now() + limit;
    loop {
        if let Some(t) = look().await {
            return Some(t);
        }
        if tokio::time::Instant::now() >= end {
            return None;
        }
        tokio::time::sleep(POLL).await;
    }
}

/// The hub's address: a working one is kept; else `--port`, the hub file, the default port.
fn hub_url(ctx: &Ctx, port: Option<u16>) -> String {
    let of = |p| format!("http://127.0.0.1:{p}");
    match (&ctx.cli.hub, port) {
        (Some(url), _) => url.clone(),
        (None, Some(p)) => of(p),
        (None, None) if ctx.paths.hub_file().is_file() => ctx.paths.hub_url(),
        (None, None) => of(HUB_PORT),
    }
}

async fn hub_says(ctx: &Ctx) -> HubSays {
    match ctx.client() {
        Ok(c) => c.hub_says(patience(ASK_LIMIT)).await,
        // No token here: this instance's hub never ran.
        Err(_) if super::listens(&ctx.cli.hub.clone().unwrap_or_else(|| ctx.paths.hub_url())) => {
            HubSays::Foreign
        }
        Err(_) => HubSays::Down,
    }
}

pub(super) async fn state(ctx: &Ctx) -> Option<State> {
    match hub_says(ctx).await {
        HubSays::State(s) => Some(*s),
        _ => None,
    }
}

/// How long `--remove` gives the host to say the coordinator it closes down, all asking included: a
/// moment on a quiet machine.
const SAID_DOWN: Duration = Duration::from_secs(30);

/// The `agent.down` a host has yet to write of the coordinator.
struct Down {
    agent: String,
    /// The hub's newest event while the agent was up: its down comes after it.
    after: Option<String>,
    /// What is left of [`SAID_DOWN`].
    left: Duration,
}

/// What to wait for once `pane` is closed; `None` where no hub answers with the coordinator in it.
async fn down_to_come(ctx: &Ctx, pane: &str) -> Option<Down> {
    let (asked, wait) = (tokio::time::Instant::now(), patience(SAID_DOWN));
    // A hub that answers with an error is asked again; one that is not there has nothing to say.
    let state = until(wait, async || match hub_says(ctx).await {
        HubSays::State(s) => Some(Some(s)),
        HubSays::Error(_) => None,
        HubSays::Down if hub_listens(ctx) => None,
        HubSays::Down | HubSays::Foreign => Some(None),
    });
    let state = tokio::time::timeout(wait, state).await.ok()???;
    let agent = state.coordinator().filter(|_| state.coordinator_in(pane))?;
    Some(Down {
        agent: agent.to_string(),
        after: state.last.clone(),
        left: wait.saturating_sub(asked.elapsed()),
    })
}

/// Waits until the host's `agent.down` is in the hub and in the local copy, which `ps` reads once
/// the hub is gone. The multiplexer tells the host of a closed pane only a moment later, and a
/// host ended before that never says it (#1901). Nothing is written here: the host takes the
/// hub's events into the copy. A look that fails is made again, for as long as the host, which
/// `host_lives` tells, and the hub are there to say it.
async fn until_said_down(ctx: &Ctx, down: &Down, host_lives: impl Fn() -> bool) -> SaidDown {
    let mut event = None;
    let said = async {
        loop {
            // Asked before the look: what one of them said last is still found.
            let both = host_lives() && hub_listens(ctx);
            if said_down(ctx, down, &mut event).await.unwrap_or(false) {
                return SaidDown::Said;
            }
            if !both {
                return SaidDown::NobodyLeft;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    };
    tokio::pin!(said);
    let quiet = down.left.min(SLOW);
    if let Ok(end) = tokio::time::timeout(quiet, &mut said).await {
        return end;
    }
    if down.left > quiet {
        say(pending(format!(
            "waiting up to {} s for the host to confirm that the coordinator ended",
            patience(SAID_DOWN).as_secs()
        )));
    }
    let rest = tokio::time::timeout(down.left - quiet, said).await;
    rest.unwrap_or(SaidDown::TimeUp)
}

/// How the wait for the host's word ended.
#[derive(Debug, PartialEq)]
enum SaidDown {
    Said,
    TimeUp,
    /// The host or the hub ended meanwhile: the word cannot come any more.
    NobodyLeft,
}

impl SaidDown {
    /// What the person is told of it.
    fn line(&self, ctx: &Ctx) -> Option<String> {
        let within = match self {
            Self::Said => return None,
            Self::TimeUp => format!(" within {} s", patience(SAID_DOWN).as_secs()),
            Self::NobodyLeft => String::new(),
        };
        let line = format!(
            "the coordinator is closed, but the host did not confirm it{within}: `agent-fleet ps` \
             may still list it"
        );
        Some(in_fleet(&line, &ctx.cli.instance))
    }
}

/// Whether something listens at an address of the hub: one under load is slow, never gone from it.
fn hub_listens(ctx: &Ctx) -> bool {
    let hubs = ctx.cli.hub.clone().unwrap_or_else(|| ctx.paths.hub_url());
    hubs.split(',').any(|hub| super::listens(hub.trim()))
}

/// One look of [`until_said_down`]; `event` keeps the id of the `agent.down` once it is found.
async fn said_down(ctx: &Ctx, down: &Down, event: &mut Option<String>) -> Result<bool> {
    if event.is_none() {
        if (state(ctx).await).is_none_or(|s| s.agents.contains_key(&down.agent)) {
            return Ok(false);
        }
        let after = down.after.as_deref();
        let downs = ctx.client()?.events_of(&["agent.down"], after).await?;
        *event = downs
            .into_iter()
            .find(|e| matches!(&e.body, Body::Known(Known::AgentDown(d)) if d.agent == down.agent))
            .map(|e| e.id);
    }
    match event {
        Some(id) => Store::open_readonly(&ctx.paths.replica())?.contains(id),
        None => Ok(false),
    }
}

/// The panes `setup` works in, and its record of them.
struct Panes {
    mux: Mux,
    made: Made,
    data_dir: PathBuf,
    session: String,
    /// herdr's; tmux has none.
    socket: Option<PathBuf>,
    /// The services' `PATH`; `None`: the hub and the host run in panes.
    services: Option<String>,
}

/// Makes and starts the service that runs `agent-fleet <args>` of this fleet.
fn own_service(ctx: &Ctx, path: &str, role: &'static str, args: &[&str]) -> Result<()> {
    let unit = own_unit(ctx, path, role, args)?;
    units::start(&ctx.paths.dir, &ctx.cli.instance, &unit)
}

/// The unit of `agent-fleet <args>`.
fn own_unit(ctx: &Ctx, path: &str, role: &'static str, args: &[&str]) -> Result<Unit<'static>> {
    let exe = crate::cmdline::this_exe()?;
    let mut command = vec![exe.to_string_lossy().into_owned()];
    if ctx.cli.instance != DEFAULT_INSTANCE {
        command.extend(["--instance".into(), ctx.cli.instance.clone()]);
    }
    command.extend(args.iter().map(|a| a.to_string()));
    let mut env = vec![("PATH".to_string(), path.to_string())];
    env.extend(fleet_env());
    if role == "host" {
        env.extend(finds_env());
    }
    Ok(Unit { role, command, env })
}

/// The unit of the fleet's tmux server.
fn tmux_unit(ctx: &Ctx, path: &str, session: &str) -> Result<Unit<'static>> {
    let mux = mux::for_host(MuxKind::Tmux, None, &ctx.cli.instance, session, None)?;
    let Mux::Tmux(tmux) = &mux else {
        bail!("no tmux server's name");
    };
    let command = vec![
        units::program(path, "tmux")?,
        "-L".into(),
        tmux.server_name().into(),
        // The fleet's server, without the person's tmux settings.
        "-f".into(),
        "/dev/null".into(),
        "-D".into(),
    ];
    let mut env = vec![("PATH".to_string(), path.to_string())];
    env.extend(finds_env());
    Ok(Unit {
        role: "tmux",
        command,
        env,
    })
}

/// What the tmux and host units need to find what `setup` sees: tmux's server, by its
/// `TMUX_TMPDIR` ([`wants_services`] has refused one that does not last), and the unit files,
/// by `XDG_CONFIG_HOME`.
fn finds_env() -> Vec<(String, String)> {
    let var = std::env::var_os;
    finds(var("TMUX_TMPDIR"), var("XDG_CONFIG_HOME"))
}

fn finds(
    tmux: Option<std::ffi::OsString>,
    config: Option<std::ffi::OsString>,
) -> Vec<(String, String)> {
    let tmux = units::tmux_dir(tmux).ok().flatten();
    let config = config
        .and_then(|c| c.into_string().ok())
        .filter(|c| Path::new(c).is_absolute());
    let tmux = tmux.map(|d| ("TMUX_TMPDIR".to_string(), d));
    let config = config.map(|c| ("XDG_CONFIG_HOME".to_string(), c));
    tmux.into_iter().chain(config).collect()
}

/// What would leave a service dead after a restart.
fn lasting(kind: MuxKind) -> Result<()> {
    let exe = crate::cmdline::this_exe()?;
    if units::is_temporary(&exe) {
        return Err(Halt::failed(
            format!(
                "this program runs from a temporary folder ({}), so a service would not find it \
                 after a restart; nothing was changed",
                exe.display()
            ),
            "install agent-fleet first, then run `agent-fleet setup --service` with that one",
        ));
    }
    if kind == MuxKind::Tmux
        && let Some(old) = units::tmux_too_old()
    {
        return Err(Halt::failed(
            format!("{old} is too old to run as a service (3.2 or later); nothing was changed"),
            "update tmux and run this again",
        ));
    }
    if kind == MuxKind::Tmux
        && let Err(dir) = units::tmux_dir(std::env::var_os("TMUX_TMPDIR"))
    {
        return Err(Halt::failed(
            format!(
                "TMUX_TMPDIR is a temporary folder ({}), where the services would not find the \
                 tmux server after a restart; nothing was changed",
                dir.display()
            ),
            "unset TMUX_TMPDIR, or set it to a folder that lasts, and run this again",
        ));
    }
    Ok(())
}

/// Whether services can be made here at all; `false` where no service manager answers.
fn services_possible(without: &str) -> Result<bool> {
    match units::here() {
        UserServices::Here => {}
        UserServices::NotYet => {
            return Err(Halt::failed(
                "setup does not make services on this system yet; nothing was changed",
                without,
            ));
        }
        UserServices::NoManager => {
            let user = std::env::var("USER").unwrap_or_else(|_| "$USER".into());
            return Err(Halt::person(
                "this computer has systemd, but your user's service manager does not answer, so \
                 no service can be made or started; nothing was changed",
                format!(
                    "run `sudo loginctl enable-linger {user}`: it starts the manager and keeps it \
                     running\nif it runs already, this shell does not say where: `export \
                     XDG_RUNTIME_DIR=/run/user/$(id -u)`\nor, for a new fleet, leave out --service: \
                     the hub and the host then run in panes"
                ),
            ));
        }
        UserServices::Absent => {
            say(note(
                "no service manager answers here (a container): the hub and the host run in panes, \
                 and after a restart of this computer the fleet does not come back by itself",
            ));
            return Ok(false);
        }
    }
    Ok(true)
}

/// Whether this run makes services: asked for, or made before. Everything that would stop it is
/// found here, before anything is changed.
fn wants_services(
    ctx: &Ctx,
    answers: &mut Answers,
    kind: MuxKind,
    before: &Made,
    running: bool,
    person: bool,
    new: bool,
) -> Result<bool> {
    let made = !run::services(&ctx.paths.dir)?.units.is_empty();
    if !made && !answers.service {
        return Ok(false);
    }
    let without = "run `agent-fleet setup` without --service";
    if !services_possible(without)? {
        return Ok(false);
    }
    lasting(kind)?;
    if made {
        return Ok(true);
    }
    let by_hand = ["hub", "host"]
        .iter()
        .any(|role| super::service(role, &ctx.cli.instance).is_some());
    let in_panes = before.panes.iter().any(|p| p.role != Role::Coordinator);
    // A move takes the hub and the host from their panes while they run: with both up it was
    // taken before this.
    if in_panes && !by_hand {
        return Err(Halt::failed(
            "this fleet was set up in panes and is not all up; a move takes it as it runs, and \
             nothing was changed",
            "run `agent-fleet setup` to bring it up, then `agent-fleet setup --service`",
        ));
    }
    if running || by_hand {
        return Err(Halt::failed(
            "this fleet already runs, not in panes of setup's; setup cannot move it to services \
             yet, and changed nothing",
            without,
        ));
    }
    if answers.agreed.contains(&Agreed::Services)
        || run::said_yes(&ctx.paths.dir, Agreed::Services)?
    {
        return Ok(true);
    }
    let names = match kind {
        MuxKind::Tmux => "the hub, the host and tmux's server",
        _ => "the hub and the host",
    };
    let what = format!(
        "{names} become services that start with the computer (and so do your other services)"
    );
    // A new fleet's one stop asks for it, with everything else.
    if !person && new {
        return Ok(false);
    }
    if person {
        say(note(units::MANAGER_ENDS));
    }
    if person && ask(&format!("Shall {what} (yes/no)"), "no")? == "yes" {
        answers.agreed.push(Agreed::Services);
        return Ok(true);
    }
    Err(Halt::person(
        format!("services need your yes: {what}. {}", units::MANAGER_ENDS),
        "say yes with `agent-fleet setup --service --agreed services`, or leave out --service",
    ))
}

impl Panes {
    /// Runs `line` in `role`'s pane: the one `setup` made and left idle, else a new one. It is
    /// recorded before anything is typed, so `--remove` finds it whatever happens next.
    async fn start(&mut self, role: Role, cwd: &Path, lines: &[String]) -> Result<String> {
        let label = match role {
            Role::Coordinator => role.name().to_string(),
            _ => format!("fleet {}", role.name()),
        };
        let mut reused = None;
        if let Some(old) = self.made.pane(role) {
            let now = read(&self.mux, &old.pane).await?;
            let labelled = self.labelled(&old.workspace, &label).await;
            if reusable(old, now.as_ref(), labelled) {
                let shell = now.and_then(|n| n.shell);
                reused = Some(MadePane {
                    shell,
                    ..old.clone()
                });
            }
        }
        let made = match reused {
            Some(m) => m,
            None => {
                let got = herdr_call(
                    &self.mux,
                    "workspace.create",
                    json!({ "cwd": cwd, "label": label }),
                )
                .await
                .context("make a workspace")?;
                let id = |v: &serde_json::Value| v.as_str().map(str::to_string);
                let pane = id(&got["root_pane"]["pane_id"]).context("no pane id")?;
                let workspace = id(&got["workspace"]["workspace_id"]).context("no workspace id")?;
                let shell = read(&self.mux, &pane).await?.and_then(|n| n.shell);
                MadePane {
                    role,
                    pane,
                    workspace,
                    shell,
                    program: None,
                    typed: false,
                }
            }
        };
        let made = MadePane {
            typed: true,
            ..made
        };
        let pane = made.pane.clone();
        self.made.put(MadePane {
            program: None,
            ..made
        });
        self.note_server().await;
        self.made.save(&self.data_dir)?;
        for line in lines {
            herdr_call(
                &self.mux,
                "pane.send_input",
                json!({ "pane_id": pane, "text": line, "keys": ["enter"] }),
            )
            .await
            .context("type into the pane")?;
        }
        Ok(pane)
    }

    /// Whether `workspace` is there under the label `setup` gave it. tmux cannot say.
    async fn labelled(&self, workspace: &str, label: &str) -> bool {
        let list = herdr_call(&self.mux, "workspace.list", json!({})).await;
        list.ok()
            .and_then(|l| l["workspaces"].as_array().cloned())
            .is_some_and(|all| {
                all.iter()
                    .any(|w| w["workspace_id"] == workspace && w["label"] == label)
            })
    }

    /// What `role`'s program said, once it is proven to have stopped ([`last_words::of_pane`]).
    async fn stopped(&self, role: Role) -> Option<Vec<String>> {
        if self.services.is_some() {
            return None;
        }
        let exe = exe_name().ok();
        let idle = |now: &Now| nothing_runs(now, exe.as_deref());
        last_words::of_pane(&self.mux, self.made.pane(role)?, idle).await
    }

    /// Records the process of `name` that `role`'s shell started.
    async fn note_program(&mut self, role: Role, name: &str) -> Result<()> {
        let Some(mut made) = self.made.pane(role).cloned() else {
            return Ok(());
        };
        let found = until(patience(PROGRAM_WAIT), async || {
            let now = read(&self.mux, &made.pane).await.ok()??;
            match child_named(&now, name) {
                Some(found) => Some(Some(found)),
                // One that stopped already will not show.
                None => self.stopped(role).await.map(|_| None),
            }
        })
        .await
        .flatten();
        made.program = found;
        self.made.put(made);
        self.made.save(&self.data_dir)
    }

    /// Records which tmux server the panes are in: `--remove` lets only that one end.
    async fn note_server(&mut self) {
        if self.socket.is_none() {
            self.made.tmux = tmux_server(&self.mux).await;
        }
    }

    /// Records the pane the host opened for the coordinator `id`, which runs `name`. Without it
    /// `--remove` would not know the coordinator for its own.
    async fn note_opened(&mut self, ctx: &Ctx, id: &str, name: &str, wait: Duration) -> Result<()> {
        let found = until(wait, async || {
            let pane = state(ctx).await?.agents.get(id)?.pane.clone()?;
            let now = read(&self.mux, &pane).await.ok()??;
            let program = child_named(&now, name)?;
            Some(MadePane {
                role: Role::Coordinator,
                pane,
                workspace: now.window.clone().unwrap_or_default(),
                shell: now.shell,
                program: Some(program),
                typed: false,
            })
        })
        .await;
        match found {
            Some(made) => {
                self.made.put(made);
                self.note_server().await;
                self.made.save(&self.data_dir)
            }
            None => Ok(()),
        }
    }

    fn running(&self, role: Role) -> bool {
        let program = self.made.pane(role).and_then(|p| p.program);
        program.is_some_and(Proven::alive)
    }
}

/// The shell's own child that is `name`: by its program, or the script a shell runs for it.
fn child_named(now: &super::made::Now, name: &str) -> Option<Proven> {
    let shell = now.shell?.pid;
    let table = crate::scan::Procs::read();
    now.under.iter().copied().find(|p| {
        table.0.get(&p.pid).is_some_and(|proc| proc.ppid == shell)
            && crate::platform::argv(p.pid)
                .iter()
                .take(2)
                .any(|a| Path::new(a).file_name().is_some_and(|f| f == name))
    })
}

/// This binary as a pane runs it: the one on `PATH` when it is this one, which stays where it is
/// through an upgrade.
fn own_program() -> Result<PathBuf> {
    let exe = std::env::current_exe().context("find this program")?;
    let real = std::fs::canonicalize(&exe).ok();
    let path = std::env::var_os("PATH").unwrap_or_default();
    Ok(setup::on(&path, "agent-fleet")
        .filter(|p| std::fs::canonicalize(p).ok() == real)
        .unwrap_or(exe))
}

/// The variables that say which fleet this is: a pane has the multiplexer's, not these.
fn fleet_env() -> Vec<(String, String)> {
    [
        "AGENT_FLEET_HOME",
        "AGENT_FLEET_CONFIG_DIR",
        "AGENT_FLEET_HUB",
    ]
    .iter()
    .filter_map(|k| Some((k.to_string(), std::env::var(k).ok()?)))
    .collect()
}

/// `agent-fleet <args>` of this instance, as typed into a shell.
fn command_line(ctx: &Ctx, args: &[&str]) -> Result<String> {
    let mut words = Vec::new();
    let env = fleet_env();
    if !env.is_empty() {
        words.push("env".to_string());
        words.extend(env.iter().map(|(k, v)| sh_quote(&format!("{k}={v}"))));
    }
    let exe = own_program()?;
    words.push(sh_quote(&exe.to_string_lossy()));
    if ctx.cli.instance != DEFAULT_INSTANCE {
        words.extend(["--instance".into(), sh_quote(&ctx.cli.instance)]);
    }
    words.extend(args.iter().map(|a| sh_quote(a)));
    Ok(words.join(" "))
}

/// `agent-fleet <args>` run here, for a step that has its own command.
fn run_own(ctx: &Ctx, cwd: &Path, socket: Option<&Path>, args: &[&str]) -> Result<()> {
    run_own_within(Duration::MAX, ctx, cwd, socket, args)
}

/// [`run_own`], ended when it has given no answer within `limit`.
pub(super) fn run_own_within(
    limit: Duration,
    ctx: &Ctx,
    cwd: &Path,
    socket: Option<&Path>,
    args: &[&str],
) -> Result<()> {
    let mut c = Command::new(own_program()?);
    if ctx.cli.instance != DEFAULT_INSTANCE {
        c.args(["--instance", &ctx.cli.instance]);
    }
    c.args(args).current_dir(cwd).stdin(Stdio::null());
    if let Some(s) = socket {
        c.env("HERDR_SOCKET_PATH", s);
    }
    let mut child = c
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .context("run agent-fleet")?;
    let start = std::time::Instant::now();
    // What these print of a failure is far under a pipe's size, so none waits for a reader.
    while child.try_wait().context("wait for agent-fleet")?.is_none() {
        if start.elapsed() >= limit {
            // The child started above; its end is waited for below.
            let _ = child.kill();
            let _ = child.wait();
            bail!("it gave no answer in {} s", limit.as_secs());
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    let out = child.wait_with_output().context("read agent-fleet")?;
    if !out.status.success() {
        bail!("{}", String::from_utf8_lossy(&out.stderr).trim());
    }
    Ok(())
}

/// The `herdr` CLI for `session`, whatever pane this runs in.
fn herdr_cli(session: &str) -> Command {
    herdr_cli_in(Vec::new(), session)
}

/// `herdr_cli`, run through `wrap`, a command that runs what follows it.
fn herdr_cli_in(wrap: Vec<String>, session: &str) -> Command {
    let mut c = match wrap.split_first() {
        Some((first, rest)) => {
            let mut c = Command::new(first);
            c.args(rest).arg("herdr");
            c
        }
        None => Command::new("herdr"),
    };
    c.env_remove("HERDR_SOCKET_PATH")
        .env_remove("HERDR_SESSION")
        .stdin(Stdio::null());
    c.args(session_flag(session));
    c
}

/// What names `session` to herdr: nothing for its default one.
fn session_flag(session: &str) -> Vec<&str> {
    match session {
        "default" => Vec::new(),
        name => vec!["--session", name],
    }
}

/// herdr on `session`, as a line tells a person to type it.
fn herdr_command(session: &str) -> String {
    let words = session_flag(session).into_iter().map(sh_quote);
    std::iter::once("herdr".to_string())
        .chain(words)
        .collect::<Vec<_>>()
        .join(" ")
}

/// The command that closes `pane` alone: its window or workspace may hold the person's own.
/// `ours`: the session `setup` works in. None for an agent of another session or multiplexer: a
/// pane of the same name there is some other pane, maybe the person's own.
fn close_command(
    kind: MuxKind,
    instance: &str,
    ours: &str,
    session: &str,
    pane: &str,
) -> Option<String> {
    // What runs in a pane shows in its name, as `remote_pane::find` reads it.
    let tmux = pane.starts_with('%');
    let same = match kind {
        MuxKind::Tmux => tmux,
        MuxKind::Herdr => !tmux && !pane.starts_with("term_") && !pane.starts_with("t3"),
        _ => false,
    };
    if !same || session != ours {
        return None;
    }
    let pane = sh_quote(&visible_line(pane));
    Some(match kind {
        MuxKind::Tmux => {
            let server = sh_quote(&format!("agent-fleet-{instance}"));
            format!("tmux -L {server} kill-pane -t {pane}")
        }
        _ => format!("{} pane close {pane}", herdr_command(session)),
    })
}

/// What a person reads when herdr will not close the `name`'s pane without the worktree
/// workspaces it groups under `workspace`, those of the same repository: each with its own close.
/// `list`: the answer to `workspace.list`.
fn grouped_under(list: &Value, workspace: &str, herdr: &str, name: &str) -> Vec<String> {
    let all = list["workspaces"].as_array().map(Vec::as_slice);
    let all = all.unwrap_or_default();
    let repository = |w: &Value| w["worktree"]["repo_key"].as_str().map(str::to_string);
    let mine = all
        .iter()
        .find(|w| w["workspace_id"] == workspace)
        .and_then(repository);
    let mut closes = Vec::new();
    for w in all {
        let same = mine.is_some() && repository(w) == mine;
        let Some(id) = w["workspace_id"].as_str() else {
            continue;
        };
        if !same || id == workspace {
            continue;
        }
        let label = visible_line(w["label"].as_str().unwrap_or_default());
        let folder = visible_line(w["worktree"]["checkout_path"].as_str().unwrap_or_default());
        closes.push(format!("  {label}: {folder}"));
        let id = sh_quote(&visible_line(id));
        closes.push(format!("    {herdr} workspace close {id}"));
    }
    if closes.is_empty() {
        return vec![format!(
            "herdr would close agents' worktree workspaces with the {name}'s pane, so it stays. \
             Look in herdr (`{herdr}`) for workspaces of this project, close them there, then run \
             this again."
        )];
    }
    let mut lines = vec![format!(
        "herdr would close these worktree workspaces with the {name}'s pane, so it stays:"
    )];
    lines.append(&mut closes);
    lines.push(format!(
        "A close ends what runs in that workspace; its folder and files stay. Look first \
         (`{herdr}`), then run this again."
    ));
    lines
}

/// The command that opens the session `setup` works in, and what that program calls the place
/// an agent runs in.
fn to_open(mux: &Mux, session: &str) -> (String, &'static str) {
    match mux {
        Mux::Tmux(tmux) => (tmux.attach_command(), "window"),
        // `setup` starts panes in no other multiplexer than these two.
        Mux::Herdr(_) | Mux::Orca(_) | Mux::T3Code(_) | Mux::Joined(_) => {
            (herdr_command(session), "workspace")
        }
    }
}

/// The socket of `session`'s server; `None` only when herdr says it does not run. A server that
/// cannot be asked is an error: it may well run.
fn herdr_socket(session: &str) -> Result<Option<PathBuf>> {
    let mut c = herdr_cli(session);
    c.args(["status", "server", "--json"]);
    let cannot = "cannot tell whether the herdr server runs (`herdr status server`)";
    let out = kill::limited_sync(c, ASK_LIMIT).context(cannot)?;
    socket_of(&out.stdout).context(cannot)
}

fn socket_of(status: &[u8]) -> Result<Option<PathBuf>> {
    let got: serde_json::Value = serde_json::from_slice(status)?;
    match (got["running"].as_bool(), got["socket"].as_str()) {
        (Some(false), _) => Ok(None),
        (Some(true), Some(socket)) => Ok(Some(socket.into())),
        _ => bail!("its answer says neither running nor not"),
    }
}

/// The session's socket, with its server started when it does not run.
async fn herdr_server(session: &str, made: &mut Made, data_dir: &Path) -> Result<PathBuf> {
    if let Some(socket) = herdr_socket(session)? {
        return Ok(socket);
    }
    use std::os::unix::process::CommandExt;
    // Outside the scope of a limited agent's command, when this is one (#2216).
    let child = herdr_cli_in(crate::limits::start_outside(Some(data_dir)), session)
        .arg("server")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .process_group(0)
        .spawn()
        .context("start the herdr server")?;
    made.server = Proven::of(child.id());
    made.save(data_dir)?;
    let socket = until(Duration::from_secs(30), async || {
        herdr_socket(session).ok().flatten()
    })
    .await;
    say(good("started the herdr server"));
    socket.with_context(|| {
        let open = herdr_command(session);
        format!("the herdr server did not come up: run `{open}` and look")
    })
}

fn session_of(
    dir: &Path,
    answers: &Answers,
    made: &Made,
    running: Option<&str>,
    kind: MuxKind,
    instance: &str,
) -> String {
    let here = match kind {
        MuxKind::Herdr => agent_id::session_here(|k| std::env::var(k).ok()),
        _ => None,
    };
    // Spawns go by the session fleet.toml names, and tmux's agents learn it from there alone.
    let record = match made.session.is_empty() {
        true => setup::named_session(dir).unwrap_or_default(),
        false => made.session.clone(),
    };
    session::of(
        answers.session.as_deref(),
        &record,
        running,
        kind,
        instance,
        here,
    )
}

/// The other fleets of this machine that can be read.
async fn other_fleets(ctx: &Ctx) -> Result<Vec<(String, State)>> {
    let own = crate::scan::real(&ctx.paths.dir.to_string_lossy());
    let all = other_instances(Some(own)).await?;
    Ok(all
        .into_iter()
        .filter_map(|(name, state)| Some((name, state.ok()?)))
        .collect())
}

/// Stops before anything starts where `--session` and fleet.toml name different sessions: the
/// agents' spawns go by the file's.
fn check_named(dir: &Path, asked: Option<&str>) -> Result<()> {
    let (Some(asked), Some(named)) = (asked, setup::named_session(dir)) else {
        return Ok(());
    };
    if asked == named {
        return Ok(());
    }
    Err(Halt::failed(
        format!(
            "`--session {asked}`, but {}/fleet.toml names the session `{named}`; nothing was \
             changed",
            dir.display()
        ),
        format!(
            "change its line to `session = \"{asked}\"`, or run `agent-fleet setup` without \
             --session"
        ),
    ))
}

/// Stops before anything starts where `session` cannot take this fleet: its panes are in
/// another one, or it holds another fleet's coordinator.
async fn check_session(ctx: &Ctx, kind: MuxKind, session: &str, made: &Made) -> Result<()> {
    let has_panes = !made.panes.is_empty();
    if has_panes && !made.session.is_empty() && made.session != session {
        return Err(Halt::failed(
            format!("setup's panes are in the herdr session `{}`", made.session),
            "run `agent-fleet setup --remove` first",
        ));
    }
    if kind != MuxKind::Herdr {
        return Ok(());
    }
    let Some(socket) = herdr_socket(session)? else {
        return Ok(());
    };
    let mux = mux::for_host(kind, Some(socket), &ctx.cli.instance, session, None)?;
    let at = format!("agent:{}/{session}/", ctx.host_name());
    let ours = state(ctx)
        .await
        .and_then(|s| s.coordinator().map(str::to_string));
    let mine = made.pane(Role::Coordinator).map(|p| p.pane.as_str());
    let others = other_fleets(ctx).await?;
    let held = session::held_by(&mux, &at, ours.as_deref(), mine, &others).await?;
    if let Some(fleet) = held {
        let own = match ctx.cli.instance.as_str() {
            DEFAULT_INSTANCE => "<name>",
            name => name,
        };
        let way = match has_panes {
            true => "take this fleet's panes away with `agent-fleet setup --remove`, then run \
                     `agent-fleet setup` again"
                .to_string(),
            false => format!("run `agent-fleet setup --session {own}`"),
        };
        return Err(Halt::failed(
            format!(
                "the herdr session `{session}` holds the coordinator of the fleet `{fleet}`, and \
                 a session takes one"
            ),
            way,
        ));
    }
    Ok(())
}

/// The multiplexer fleet.toml names; an error while the file cannot be read, where
/// [`fleet_config::mux_kind`] takes herdr.
fn multiplexer_of(dir: &Path) -> Result<MuxKind> {
    fleet_config::registered(dir)
        .and_then(|_| fleet_config::mux_kind(dir))
        .with_context(|| format!("{}/fleet.toml cannot be read", dir.display()))
}

/// The multiplexer of `session`, its server up.
async fn multiplexer(
    ctx: &Ctx,
    kind: MuxKind,
    session: &str,
    made: &mut Made,
) -> Result<(Mux, Option<PathBuf>)> {
    let socket = match kind {
        MuxKind::Herdr => Some(herdr_server(session, made, &ctx.paths.dir).await?),
        MuxKind::Tmux => None,
        MuxKind::Orca | MuxKind::T3Code => {
            return Err(Halt::person(
                "setup starts panes in herdr or tmux only",
                "start `agent-fleet hub` and `agent-fleet host` yourself \
                 (https://github.com/kirmalyshev/agent-fleet/blob/main/docs/GUIDE.md)",
            ));
        }
    };
    let mux = mux::for_host(kind, socket.clone(), &ctx.cli.instance, session, None)?;
    Ok((mux, socket))
}

/// The profile of `program` on its strongest model, by `Program`'s list; one that names no
/// model, or another, comes after those.
fn strongest_profile(fleet: &FleetConfig, program: &str, wanted: Option<&str>) -> Option<String> {
    let order = Program::of(program).map_or(&[][..], |p| p.start.strongest);
    let rank = |p: &fleet_config::Profile| {
        let model = model_of(&p.args);
        let strength = model
            .and_then(|m| order.iter().position(|s| m.contains(s)))
            .unwrap_or(order.len());
        // `[coordinator] model` comes before strength.
        (wanted.is_none() || model != wanted, strength)
    };
    fleet
        .profiles
        .iter()
        .filter(|(_, p)| p.kind == program)
        .min_by_key(|(_, p)| rank(p))
        .map(|(name, _)| name.clone())
}

/// The model of the strongest profile of `program`, when it names one.
pub(crate) fn strongest_model(fleet: &FleetConfig, program: &str) -> Option<String> {
    let profile = strongest_profile(fleet, program, None)?;
    model_of(&fleet.profiles.get(&profile)?.args).map(String::from)
}

/// The model a profile's `args` name, in either spelling.
fn model_of(args: &[String]) -> Option<&str> {
    let mut args = args.iter();
    while let Some(a) = args.next() {
        if a == "--model" {
            return args.next().map(String::as_str);
        }
        if let Some(m) = a.strip_prefix("--model=") {
            return Some(m);
        }
    }
    None
}

/// What the coordinator runs on, and the line that changes it. Only where `[coordinator] model`
/// is set: without it nobody chose, and `setup --guide` has what an agent answers when asked. No
/// profile on that model: the line shows the one it runs on instead.
fn say_model(dir: &Path, on: &str) {
    say(fyi(format!(
        "the coordinator runs on {on}; to change it, set `model` under `[coordinator]` in \
         {}/fleet.toml: it counts from the coordinator's next start",
        dir.display()
    )));
}

/// The agent program to run the coordinator, and the repository with its checkout: everything a
/// person is asked, before anything is changed.
struct Choice {
    program: &'static str,
    /// To be connected in this run.
    repo: Option<(String, PathBuf)>,
    /// Asked for by name and connected already.
    named: Option<String>,
    no_forge: bool,
    /// The server the repository is on, when it is not GitHub.
    server: Option<setup::OnServer>,
    /// Where it is kept, still to be said by someone who is asked nothing in place.
    open: Option<elsewhere::Open>,
}

impl Choice {
    fn off_github(&self) -> bool {
        self.no_forge || self.server.is_some() || self.open.is_some()
    }

    /// Of the connected `repos` the one this run is about when it connects none: the one that was
    /// asked for, else the first.
    fn connected(&self, repos: BTreeMap<String, PathBuf>) -> Option<(String, PathBuf)> {
        let asked = |slug: &String| self.named.as_ref().is_none_or(|named| named == slug);
        repos.into_iter().find(|(slug, _)| asked(slug))
    }
}

/// Takes `--agreed <yes>` out of the words of a command, in either spelling.
fn drop_yes(args: &mut Vec<String>, yes: Agreed) {
    let (word, joined) = (yes.word(), format!("--agreed={}", yes.word()));
    args.retain(|a| *a != joined);
    while let Some(i) = args
        .windows(2)
        .position(|w| w[0] == "--agreed" && w[1] == word)
    {
        args.drain(i..=i + 1);
    }
}

/// This call, to be run again from anywhere, with every choice it was given. `merges`: the one
/// a person made at the question, which no file has yet.
fn same_command(instance: &str, data: &Path, merges: Option<&str>) -> String {
    let mut args: Vec<String> = std::env::args_os()
        .map(|a| a.to_string_lossy().into_owned())
        .collect();
    // A yes this fleet has written down is not asked of the person again.
    if run::said_yes(data, Agreed::WorkWithoutAsking).unwrap_or(false) {
        drop_yes(&mut args, Agreed::WorkWithoutAsking);
    }
    with_merges(&mut args, merges);
    in_this_folder(&with_instance(args, instance))
}

fn with_merges(args: &mut Vec<String>, chosen: Option<&str>) {
    let given = |a: &String| a == "--merges" || a.starts_with("--merges=");
    if let Some(word) = chosen.filter(|_| !args.iter().any(given)) {
        args.extend(["--merges".into(), word.into()]);
    }
}

fn with_instance(mut args: Vec<String>, instance: &str) -> Vec<String> {
    if instance != DEFAULT_INSTANCE && !args.iter().any(|a| a.starts_with("--instance")) {
        args.splice(1..1, ["--instance".into(), instance.to_string()]);
    }
    args
}

/// `args` as one line for a shell, to be run from anywhere.
fn in_this_folder(args: &[String]) -> String {
    let words: Vec<String> = args.iter().map(|a| sh_quote(a)).collect();
    let call = words.join(" ");
    match std::env::current_dir() {
        Ok(cwd) => format!("cd {} && {call}", sh_quote(&cwd.to_string_lossy())),
        Err(_) => call,
    }
}

/// Claude's trust in the folders, which only the person can give (#2151): asked for before
/// anything starts, all folders at once. The fleet writes none.
fn trust_first(
    dir: &Path,
    data: &Path,
    choice: &Choice,
    instance: &str,
    merges: Option<&str>,
    person: bool,
) -> Result<()> {
    if !claude_setup(choice.program) {
        return Ok(());
    }
    let all = claude_folders(dir, choice);
    // With no repository, `connect` says what is missing.
    let Some((repo, _)) = all.last() else {
        return Ok(());
    };
    let folders: Vec<(&Path, &str)> = all
        .iter()
        .map(|(f, name)| (f.as_path(), *name))
        .filter(|(f, _)| lean::root_has_not_trusted(f))
        .collect();
    let mut next = Vec::new();
    if !person {
        next.push("Ask the person to do this. Never answer for them.".to_string());
    }
    if folders.is_empty() {
        if !lean::root_first_start_open() {
            return Ok(());
        }
        next.push("Once, in a terminal: start Claude and answer its first questions.".into());
        next.push(format!("  Type:    {}", lean::root_trust_command(repo)));
        next.push("  Leave:   /exit".into());
        return Err(Halt::before_anything(
            "setup has started nothing yet",
            next.join("\n"),
            same_command(instance, data, merges),
        ));
    }
    let named: Vec<&str> = folders.iter().rev().map(|(_, name)| *name).collect();
    next.push(format!(
        "Once, in a terminal: tell Claude that you trust {}.",
        named.join(" and ")
    ));
    if folders.len() > 1 {
        next.push("Do all three lines for one folder, then for the other.".into());
    }
    for (n, (folder, _)) in folders.iter().enumerate() {
        next.push(format!("  Type:    {}", lean::root_trust_command(folder)));
        if n == 0 {
            next.push("  Claude may ask about colours and show a notice: answer them.".into());
        }
        next.push("  Choose:  Yes, I trust this folder".into());
        next.push("  Leave:   /exit".into());
    }
    Err(Halt::before_anything(
        "setup has started nothing yet",
        next.join("\n"),
        same_command(instance, data, merges),
    ))
}

const PROJECT_FOLDER: &str = "your project's folder";

/// The folders Claude is started in: the coordinator's own, when it has one, and last the
/// project's checkout. None with no repository.
fn claude_folders(dir: &Path, choice: &Choice) -> Vec<(PathBuf, &'static str)> {
    let repo = match &choice.repo {
        Some((_, checkout)) => Some(checkout.clone()),
        None => choice
            .connected(fleet_config::registered(dir).unwrap_or_default())
            .map(|(_, checkout)| checkout),
    };
    let Some(repo) = repo else { return Vec::new() };
    let repo = setup::toplevel(&repo).unwrap_or(repo);
    // A coordinator.cwd that cannot be used is refused where it is used.
    let own = rotate::coordinator_folder(dir).ok().flatten();
    let own = own.filter(|own| std::fs::canonicalize(&repo).ok().as_ref() != Some(own));
    let own = own.map(|f| (f, "the folder the coordinator works in"));
    own.into_iter().chain([(repo, PROJECT_FOLDER)]).collect()
}

/// The program of the coordinator that is up.
async fn coordinator_program(ctx: &Ctx) -> Option<String> {
    let state = state(ctx).await?;
    let id = state.coordinator()?;
    state.agents.get(id)?.kind.clone()
}

/// What this call was given, after the program's own name.
fn typed_args() -> Vec<String> {
    std::env::args_os()
        .skip(1)
        .map(|a| a.to_string_lossy().into_owned())
        .collect()
}

/// This call for the person's agent to run next: every word it was given, so that no choice is
/// lost, then what was found and the yes a new fleet cannot do without. A folder or file is
/// named whole: the call may be run from elsewhere.
fn next_command(typed: &[String], instance: &str, choice: &Choice) -> String {
    let whole = |p: &str| {
        let real = std::fs::canonicalize(p).or_else(|_| std::path::absolute(p));
        real.map_or_else(|_| p.to_string(), |p| p.to_string_lossy().into_owned())
    };
    // By its name where `PATH` leads to this very program, else by its whole path.
    let exe = own_program().ok().filter(|exe| {
        let path = std::env::var_os("PATH").unwrap_or_default();
        setup::on(&path, "agent-fleet").as_ref() != Some(exe)
    });
    let mut words = vec![exe.map_or_else(
        || "agent-fleet".to_string(),
        |exe| exe.to_string_lossy().into_owned(),
    )];
    let given = |flag: &str| {
        typed
            .iter()
            .any(|a| a == flag || a.strip_prefix(flag).is_some_and(|r| r.starts_with('=')))
    };
    if instance != DEFAULT_INSTANCE && !given("--instance") {
        words.extend(["--instance".into(), instance.into()]);
    }
    let mut path_next = false;
    for word in typed {
        let paths = ["--checkout", "--token-file"];
        words.push(match word.split_once('=') {
            Some((flag, value)) if paths.contains(&flag) => format!("{flag}={}", whole(value)),
            _ if path_next => whole(word),
            _ => word.clone(),
        });
        path_next = paths.contains(&word.as_str());
    }
    if let Some((slug, checkout)) = &choice.repo {
        if !given("--repo") {
            words.extend(["--repo".into(), slug.clone()]);
        }
        if !given("--checkout") {
            words.extend(["--checkout".into(), whole(&checkout.to_string_lossy())]);
        }
    }
    if !given("--program") {
        words.extend(["--program".into(), choice.program.into()]);
    }
    let yes = Agreed::WorkWithoutAsking.word();
    let said = typed.windows(2).any(|w| w[0] == "--agreed" && w[1] == yes)
        || typed.contains(&format!("--agreed={yes}"));
    if !said {
        words.extend(["--agreed".into(), yes.into()]);
    }
    let words: Vec<String> = words.iter().map(|w| sh_quote(w)).collect();
    words.join(" ")
}

/// What decides whether `setup` waits after the lines of [`chat::CLEANS`] (#2957).
struct Pause {
    /// A person at a terminal, in and out.
    person: bool,
    /// They were asked something after the lines: there they could stop. A question before them,
    /// as the one for the repository, is no such chance.
    asked: bool,
    /// `--agreed` was given.
    agreed: bool,
    /// A host of this fleet runs here.
    host: bool,
    /// An earlier run is on record: it waited, or had no need to.
    again: bool,
}

impl Pause {
    fn due(&self) -> bool {
        self.person && !(self.asked || self.agreed || self.host || self.again)
    }
}

/// Says what the fleet cleans up. Only a question from here on is a chance to stop.
fn say_cleans() {
    println!("{}\n", chat::cleans());
    ASKED.store(false, Relaxed);
}

/// Waits for Enter alone: a typed "no" is no yes, and neither is the end of the input.
fn wait_for_enter() -> Result<()> {
    loop {
        print!("Press Enter to go on, Ctrl-C to stop: ");
        std::io::stdout().flush()?;
        let mut said = String::new();
        if std::io::stdin().read_line(&mut said)? == 0 {
            println!();
            return Err(Halt::person(
                "setup has started nothing yet",
                "press Enter where it asks, to go on",
            ));
        }
        if said.trim().is_empty() {
            return Ok(());
        }
    }
}

/// What a new fleet needs from its person before anything starts (#2227). `person` reads the
/// output and is asked in place; anyone else is stopped once, with everything in it.
#[allow(clippy::too_many_arguments)]
fn before_a_new_fleet(
    ctx: &Ctx,
    dir: &Path,
    answers: &mut Answers,
    choice: &Choice,
    kind: MuxKind,
    session: &str,
    gh: bool,
    agents: &[Found],
    person: bool,
) -> Result<()> {
    let data = &ctx.paths.dir;
    let said =
        |what| -> Result<bool> { Ok(answers.agreed.contains(&what) || run::said_yes(data, what)?) };
    let chosen = said(Agreed::CoordinatorInT3Code)? || said(Agreed::CoordinatorInHerdr)?;
    let offer = match chosen {
        true => Offer::No,
        false => chat::offer(kind, choice.program),
    };
    if person {
        if let Some(question) = chat::question(offer) {
            let yes = ask(question, "no")? == "yes";
            answers.agreed.push(match yes {
                true => Agreed::CoordinatorInT3Code,
                false => Agreed::CoordinatorInHerdr,
            });
        }
        while crate::writers::WRITERS_ON && answers.merges.is_none() {
            answers.merges = merge_mode::picked(&ask(merge_mode::QUESTION, "1")?).map(String::from);
        }
        return Ok(());
    }
    let unasked = !said(Agreed::WorkWithoutAsking)?;
    let has_services = said(Agreed::Services)?;
    let may_serve = !has_services && units::here() == UserServices::Here && lasting(kind).is_ok();
    let claude = claude_setup(choice.program);
    let folders = match claude {
        true => claude_folders(dir, choice),
        false => Vec::new(),
    };
    let trust: Vec<(&'static str, String)> = folders
        .iter()
        .filter(|(f, _)| lean::root_has_not_trusted(f))
        .map(|(f, name)| {
            let drawn = match *name {
                PROJECT_FOLDER => "your folder",
                own => own,
            };
            (drawn, lean::root_trust_command(f))
        })
        .collect();
    let start = folders
        .last()
        .filter(|_| trust.is_empty() && lean::root_first_start_open())
        .map(|(f, _)| lean::root_trust_command(f));
    let open = unasked
        || offer == Offer::Chat
        || (answers.service && !has_services)
        || !trust.is_empty()
        || start.is_some()
        || choice.open.is_some();
    if !open {
        say_cleans();
        return Ok(());
    }
    let unasked = match unasked {
        true => agents
            .iter()
            .filter_map(|a| Program::of(a.kind).map(|p| p.title))
            .collect(),
        false => Vec::new(),
    };
    let stop = chat::Stop {
        unasked,
        choice: (offer == Offer::Chat).then(|| herdr_command(session)),
        closed: offer == Offer::Closed,
        merges: crate::writers::WRITERS_ON && answers.merges.is_none(),
        services: may_serve.then_some(match kind {
            MuxKind::Tmux => "the hub, the host and tmux's server",
            _ => "the hub and the host",
        }),
        test: !said(Agreed::TestTask)?,
        gh: gh && !choice.off_github(),
        kept: choice.open.as_ref().map(elsewhere::Open::said),
        trust,
        start,
        command: next_command(&typed_args(), &ctx.cli.instance, choice),
    };
    Err(Halt::asks(stop.said()))
}

/// Those of `agents` that may be the coordinator. With none, all: the start itself refuses with its
/// reason, and a fleet whose coordinator runs already goes on.
fn may_coordinate(agents: &[Found]) -> Vec<&Found> {
    let fits = |a: &&Found| !matches!(coordinates(a.kind, true), Fit::Refused(_));
    let fit: Vec<&Found> = agents.iter().filter(fits).collect();
    match fit.is_empty() {
        true => agents.iter().collect(),
        false => fit,
    }
}

fn choose(dir: &Path, answers: &Answers, agents: &[Found], person: bool) -> Result<Choice> {
    let offered = may_coordinate(agents);
    let usable: Vec<&'static str> = offered
        .iter()
        .filter(|a| a.signed_in != Some(false))
        .map(|a| a.kind)
        .collect();
    let all: Vec<&'static str> = offered.iter().map(|a| a.kind).collect();
    let named = |k: &str| agents.iter().map(|a| a.kind).find(|a| *a == k);
    let first = usable.first().or(all.first()).copied();
    let first = first.context("no agent program is installed")?;
    let program = match &answers.program {
        Some(k) => named(k).with_context(|| format!("{k} is not installed here"))?,
        None if person && all.len() > 1 => loop {
            let said = ask(
                &format!(
                    "Which agent program runs the coordinator ({})",
                    all.join(", ")
                ),
                first,
            )?;
            if let Some(k) = named(&said) {
                break k;
            }
        },
        None => first,
    };
    let registered = fleet_config::registered(dir).unwrap_or_default();
    let cwd = match &answers.checkout {
        Some(d) => d.clone(),
        None => std::env::current_dir()?,
    };
    let top = setup::toplevel(&cwd);
    // Off GitHub the name is a label: the last two segments of the origin are offered.
    let here = top.as_deref().and_then(|top| {
        fleet_config::slug_of(top).or_else(|| orphanpr::slug_of(&forge::origin(top)?))
    });
    let repo = match &answers.repo {
        Some(r) => Some(r.clone()),
        // One is connected and no other was asked for: nothing to ask.
        None if !registered.is_empty() => None,
        None if person => {
            let said = ask(
                "Which repository (owner/repo)",
                here.as_deref().unwrap_or(""),
            )?;
            Some(said).filter(|s| !s.is_empty())
        }
        None => here.clone(),
    };
    let mut named = None;
    let repo = match repo {
        // With a server named, the connection is looked at again: the same one changes nothing.
        Some(r) if registered.contains_key(&r) && answers.forge.is_none() => {
            named = Some(r);
            None
        }
        Some(r) => {
            let is_here = here.as_ref().is_some_and(|h| h.eq_ignore_ascii_case(&r));
            let checkout = match (&answers.checkout, is_here) {
                (Some(d), _) => d.clone(),
                (None, true) => cwd,
                (None, false) if person => {
                    PathBuf::from(ask(&format!("The folder of {r}'s checkout"), ".")?)
                }
                (None, false) => cwd,
            };
            Some((r, checkout))
        }
        None => None,
    };
    let kept = elsewhere::kept(dir, answers, repo.as_ref(), person)?;
    Ok(Choice {
        program,
        repo,
        named,
        no_forge: kept.no_forge,
        server: kept.server,
        open: kept.open,
    })
}

async fn hub(ctx: &Ctx, panes: &mut Panes, home: &Path) -> Result<()> {
    let url = ctx.cli.hub.clone().unwrap_or_default();
    match hub_says(ctx).await {
        HubSays::State(_) => {
            say(good(format!("the hub answers at {url}")));
            return Ok(());
        }
        HubSays::Error(why) => {
            return Err(Halt::failed(
                format!("the hub at {url} answers with an error: {why}"),
                "look at the hub's own output, and start it again",
            ));
        }
        HubSays::Foreign => {
            let what = format!("something else answers at {url}, not this instance's hub");
            if !local(&url) {
                return Err(Halt::failed(what, "free that port"));
            }
            return Err(last_words::port_taken(what, port_of(&url)?, &again(ctx)?));
        }
        HubSays::Down => {}
    }
    if panes.services.is_none()
        && let Some(start) = service("hub", &ctx.cli.instance)
    {
        return Err(Halt::failed(
            "the hub is installed as a service and is not running",
            format!("run `{start}`"),
        ));
    }
    let elsewhere = ctx.paths.hub_file().is_file() && !ctx.paths.hub_db().exists();
    if elsewhere || !local(&url) {
        return Err(Halt::failed(
            format!("the hub at {url} does not answer and runs on another machine"),
            "start it there, or open the way to it",
        ));
    }
    let port = port_of(&url)?;
    let listen = format!("127.0.0.1:{port}");
    if let Some(path) = &panes.services {
        own_service(ctx, path, "hub", &["hub", "--listen", &listen])?;
    } else if !panes.running(Role::Hub) {
        let line = command_line(ctx, &["hub", "--listen", &listen])?;
        panes.start(Role::Hub, home, &[line]).await?;
        panes.note_program(Role::Hub, &exe_name()?).await?;
    }
    let up = until(patience(HUB_WAIT), async || match state(ctx).await {
        Some(_) => Some(None),
        None => panes.stopped(Role::Hub).await.map(Some),
    })
    .await;
    if let Some(Some(said)) = &up {
        return Err(stopped(ctx, Role::Hub, said, port)?);
    }
    match up {
        Some(_) => say(good(format!("started the hub at {url}"))),
        None => {
            return Err(Halt::failed(
                format!("the hub does not answer at {url}"),
                match panes.services {
                    Some(_) => "`systemctl --user status 'agent-fleet-*'` says why",
                    None => "read the pane `fleet hub`: it says why",
                },
            ));
        }
    }
    Ok(())
}

fn port_of(url: &str) -> Result<u16> {
    let url = reqwest::Url::parse(url)?;
    Ok(url.port_or_known_default().unwrap_or(HUB_PORT))
}

/// This call, for a stop that says what to run next.
fn again(ctx: &Ctx) -> Result<last_words::Again> {
    let instance = &ctx.cli.instance;
    let args: Vec<String> = std::env::args_os()
        .map(|a| a.to_string_lossy().into_owned())
        .collect();
    let outright = std::env::var_os("AGENT_FLEET_HUB").is_some()
        || args.iter().any(|a| a == "--hub" || a.starts_with("--hub="));
    Ok(last_words::Again {
        same: same_command(instance, &ctx.paths.dir, None),
        args: with_instance(args, instance),
        words: in_this_folder,
        port_stays: outright || host_runs(&ctx.paths.dir)?,
    })
}

/// The stop for `role`'s program, which ended as it started with `said`.
fn stopped(ctx: &Ctx, role: Role, said: &[String], port: u16) -> Result<anyhow::Error> {
    let home = std::env::var("HOME").unwrap_or_default();
    let host = ctx.host_name();
    let again = again(ctx)?;
    Ok(last_words::halt(role, said, port, &home, &host, &again))
}

fn exe_name() -> Result<String> {
    let exe = own_program()?;
    let name = exe.file_name().context("this program has no name")?;
    Ok(name.to_string_lossy().into_owned())
}

/// When this machine's host last reported.
async fn reported(ctx: &Ctx) -> Option<DateTime<Utc>> {
    state(ctx).await?.hosts.get(&ctx.host_name()).map(|h| h.ts)
}

fn recent(ts: DateTime<Utc>) -> bool {
    Utc::now() - ts < crate::state::HOST_DOWN_AFTER
}

/// The request for the agent `id` that no host has answered yet, while it can still be.
async fn pending_spawn(ctx: &Ctx, id: &str) -> Option<String> {
    let state = state(ctx).await?;
    let open = state.spawns.iter().find(|(_, s)| {
        s.request.agent == id
            && s.result().is_none()
            && Utc::now() - s.since < crate::state::REQUEST_MAX_AGE
    });
    open.map(|(request, _)| request.clone())
}

/// The request that started the coordinator `id`, or is about to: one a host is running now, else
/// of those it answered ok the latest, else the latest it has not answered. One rule, so that no path takes for this fleet's
/// own what another asked for.
fn start_of<'a>(state: &'a State, id: &str) -> Option<(&'a String, &'a Spawn)> {
    let of = state.spawns.iter().filter(|(_, s)| s.request.agent == id);
    // A start under way may already be up with its role: an older ok says nothing about it.
    let running = of.clone().filter(|(_, s)| s.start().is_some());
    let ran = of.clone().filter(|(_, s)| s.result().is_some_and(|r| r.ok));
    running
        .max_by_key(|(_, s)| s.since)
        .or_else(|| ran.max_by_key(|(_, s)| s.answered()))
        .or_else(|| {
            of.filter(|(_, s)| s.result().is_none())
                .max_by_key(|(_, s)| s.since)
        })
}

/// Whether `me` asked for the coordinator `id`.
fn asked_by(state: &State, id: &str, me: &str) -> bool {
    start_of(state, id).is_some_and(|(_, s)| s.by == me)
}

/// The request of a coordinator that is just starting, whoever asked for it: no host has answered
/// it yet, or one has and the agent is not reported. A second request beside it would be refused
/// for the name, or, once the agent is up, never answered.
fn starting(state: &State, id: &str, now: DateTime<Utc>) -> Option<String> {
    if state.agents.contains_key(id) {
        return None;
    }
    let of = state.spawns.iter().filter(|(_, s)| s.request.agent == id);
    let open = of
        .clone()
        .find(|(_, s)| s.result().is_none() && now - s.since < crate::state::REQUEST_MAX_AGE);
    // Answered, and neither too long ago to be on its way nor ended since.
    let unreported = || {
        start_of(state, id).filter(|(_, s)| {
            s.answered().is_some_and(|at| {
                now - at < crate::state::HOST_DOWN_AFTER
                    && state.agents.away_since(id).is_none_or(|down| down < at)
            })
        })
    };
    open.or_else(unreported).map(|(request, _)| request.clone())
}

/// Writes down the coordinator that is up when this fleet's own `/me` asked for it: it may have
/// come out of the queue, or of an earlier run's request, after the step that asked gave up.
/// Without the record `--remove` would not know it for its own.
async fn record_coordinator(ctx: &Ctx, panes: &mut Panes, program: &str, id: &str) -> Result<()> {
    // On herdr `setup` opens the pane itself, and records it then.
    if panes.socket.is_some() {
        return Ok(());
    }
    let Some(state) = state(ctx).await else {
        return Ok(());
    };
    let me = format!("agent:{}/{}/me", ctx.host_name(), panes.session);
    let asked = asked_by(&state, id, &me);
    let pane = state.agents.get(id).and_then(|a| a.pane.as_deref());
    let known = panes.made.pane(Role::Coordinator).is_some_and(|made| {
        Some(made.pane.as_str()) == pane && made.program.is_some_and(Proven::alive)
    });
    if !asked || known {
        return Ok(());
    }
    let exe = Program::of(program).map_or(program, |p| p.process);
    panes
        .note_opened(ctx, id, exe, patience(PROGRAM_WAIT))
        .await
}

/// Why the coordinator waits in this host's spawn queue, when it does. Whichever repository its
/// request names: an earlier run may have been about another one.
async fn queued_coordinator(ctx: &Ctx) -> Option<String> {
    let host = ctx.host_name();
    let state = state(ctx).await?;
    let mine = state.queued.values().find(|q| {
        q.phase.open()
            && q.request.host == host
            && q.request.args.iter().any(|a| a == "root-coordinator")
    });
    mine.map(|q| q.request.reason.clone())
}

/// Whether the coordinator `id`, queued before, is out of the queue and being started. One
/// that was dropped or whose retry failed is not: nothing is left to wait for.
async fn out_of_queue(ctx: &Ctx, id: &str) -> bool {
    queued_coordinator(ctx).await.is_none()
        && state(ctx)
            .await
            .is_some_and(|s| starting(&s, id, Utc::now()).is_some())
}

fn for_its_role(wait: Duration, open: &str, place: &str) -> String {
    format!(
        "waiting up to {} s for the coordinator to take its role (`{open}`, {place} \
         `coordinator` shows it)",
        wait.as_secs()
    )
}

/// Waits for the answer to `request`, as long as for one asked now.
async fn answered(ctx: &Ctx, request: &str) -> Result<()> {
    let result = until(patience(SPAWN_WAIT), async || {
        let state = state(ctx).await?;
        state.spawns.get(request).and_then(|s| s.result().cloned())
    })
    .await;
    match result {
        Some(r) if r.ok => Ok(()),
        Some(r) => bail!("spawn failed: {}", r.error.unwrap_or_default()),
        None => bail!("it gave no answer in {} s", SPAWN_WAIT.as_secs()),
    }
}

/// The report of this computer's host that may be of one that runs now.
async fn last_report(ctx: &Ctx) -> Option<DateTime<Utc>> {
    let ts = reported(ctx).await;
    ts.filter(|ts| recent(*ts) && !ended_since(&ctx.paths.dir, *ts))
}

/// Whether no host runs here: none holds its lock, and none has reported for longer than one
/// report interval.
async fn host_gone(ctx: &Ctx) -> Result<bool> {
    let gap = chrono::Duration::from_std(report_gap())?;
    let lately = last_report(ctx)
        .await
        .is_some_and(|ts| Utc::now() - ts < gap);
    Ok(!host_runs(&ctx.paths.dir)? && !lately)
}

/// What the multiplexer says of the pane listed for an agent.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Seen {
    /// No server runs, so nothing runs in it.
    NoServer,
    /// It could not be asked: nothing is proven.
    NoAnswer,
    Missing,
    ShellOnly,
    Busy,
}

/// Whether a listed agent is proven gone. `recorded_alive`: the program `setup` recorded for it
/// still runs. `seen` is `None` for one with no [`mux_pane`], which no multiplexer can speak of.
/// A rotated agent is a new program in the same pane, so the recorded one having ended proves
/// nothing alone.
fn proven_gone(recorded_alive: bool, seen: Option<Seen>) -> bool {
    !recorded_alive && matches!(seen, Some(Seen::NoServer | Seen::Missing | Seen::ShellOnly))
}

/// The listed pane, when it is one a multiplexer can speak of: a T3 Code chat's is not.
fn mux_pane(pane: Option<&str>) -> Option<&str> {
    pane.filter(|p| !mux::chat_pane(p))
}

/// Whether the agent `id`, which the hub lists on this computer, is [`proven_gone`] from it.
/// Another computer's is taken as listed. `mux` is `None` when no server runs.
pub(super) async fn gone_from_here(ctx: &Ctx, mux: Option<&Mux>, made: &Made, id: &str) -> bool {
    let here = agent_id::agent_place(id).is_some_and(|(host, _)| host == ctx.host_name());
    let Some(state) = state(ctx).await.filter(|_| here) else {
        return false;
    };
    let Some(agent) = state.agents.get(id) else {
        return false;
    };
    let seen = match (mux_pane(agent.pane.as_deref()), mux) {
        (None, _) => None,
        (Some(_), None) => Some(Seen::NoServer),
        (Some(pane), Some(mux)) => Some(match read(mux, pane).await {
            Ok(None) => Seen::Missing,
            Ok(Some(now)) => {
                let kind = agent.kind.as_deref().and_then(Program::of);
                if nothing_runs(&now, kind.map(|p| p.process)) {
                    Seen::ShellOnly
                } else {
                    Seen::Busy
                }
            }
            Err(_) => Seen::NoAnswer,
        }),
    };
    let program = made.pane(Role::Coordinator).and_then(|p| p.program);
    proven_gone(program.is_some_and(Proven::alive), seen)
}

/// Whether only a shell is left in the pane read as `now`. A pane whose first process is the
/// agent's own program `exe` runs it.
fn nothing_runs(now: &Now, exe: Option<&str>) -> bool {
    let first_is_it = now.shell.zip(exe).is_some_and(|(shell, exe)| {
        crate::platform::argv(shell.pid)
            .iter()
            .take(2)
            .any(|a| Path::new(a).file_name().is_some_and(|f| f == exe))
    });
    now.under.is_empty() && !first_is_it
}

/// [`gone_from_here`] for `setup --check`, which has no multiplexer open and starts none.
pub(super) async fn gone(ctx: &Ctx, dir: &Path, id: &str) -> bool {
    let Ok(kind @ (MuxKind::Herdr | MuxKind::Tmux)) = multiplexer_of(dir) else {
        return false;
    };
    let (Some((_, session)), Ok(made)) = (agent_id::agent_place(id), Made::load(&ctx.paths.dir))
    else {
        return false;
    };
    let socket = match kind {
        MuxKind::Herdr => match herdr_socket(session) {
            Ok(Some(socket)) => Some(socket),
            // No server: nothing runs in it.
            Ok(None) => return gone_from_here(ctx, None, &made, id).await,
            Err(_) => return false,
        },
        _ => None,
    };
    let Ok(mux) = mux::for_host(kind, socket, &ctx.cli.instance, session, None) else {
        return false;
    };
    gone_from_here(ctx, Some(&mux), &made, id).await
}

/// How long the host's lock must stay free. A host that execs itself takes it again within
/// milliseconds; a sealed one exits, and its system service (`RestartSec=2`, which [`service`]
/// does not look for) starts it again.
const GONE_OVER: Duration = Duration::from_secs(5);

/// Whether the last report proves this computer's host gone: it is of this very build, whose
/// hosts hold their lock for as long as they run, and the lock's file is there and stays
/// free. Of
/// another build, or with no file, it is not known.
async fn proved_gone(ctx: &Ctx) -> Result<bool> {
    let state = state(ctx).await;
    let build = state.and_then(|s| s.hosts.get(&ctx.host_name())?.commit.clone());
    let ours = build.is_some() && build.as_deref() == crate::cmdline::COMMIT;
    if !ours {
        return Ok(false);
    }
    say(pending(format!(
        "looking for {} s that no host of this computer takes its lock",
        GONE_OVER.as_secs()
    )));
    host_lock_stays_free(&ctx.paths.dir, GONE_OVER).await
}

async fn host(ctx: &Ctx, panes: &mut Panes, home: &Path) -> Result<()> {
    let name = ctx.host_name();
    let reports = || say(good(format!("this machine's host ({name}) reports")));
    let runs = host_runs(&ctx.paths.dir)?;
    let last = last_report(ctx).await;
    if runs && last.is_some() {
        reports();
        return Ok(());
    }
    // Not known: a host may run that holds no lock. Its next report says.
    if !runs
        && let Some(seen) = last
        && !proved_gone(ctx).await?
    {
        say(pending(format!(
            "the hub heard this computer's host a moment ago, and whether it still runs is not \
             known: waiting up to {} s for its next report before starting one",
            report_gap().as_secs()
        )));
        let next = async || reported(ctx).await.filter(|ts| *ts > seen);
        if until(patience(report_gap()), next).await.is_some() {
            reports();
            return Ok(());
        }
    }
    if !runs
        && panes.services.is_none()
        && let Some(start) = service("host", &ctx.cli.instance)
    {
        return Err(Halt::failed(
            "the host is installed as a service and does not report",
            format!("run `{start}`"),
        ));
    }
    let since = Utc::now() - chrono::Duration::seconds(1);
    let start = !runs && (panes.services.is_some() || !panes.running(Role::Host));
    if start {
        let socket = panes.socket.as_ref();
        let socket = socket.map(|s| s.to_string_lossy().into_owned());
        let session = panes.session.clone();
        let mut args = vec!["host", "--session", &session];
        if let Some(s) = &socket {
            args.extend(["--herdr-socket", s]);
        }
        match &panes.services {
            Some(path) => own_service(ctx, path, "host", &args)?,
            None => {
                let line = command_line(ctx, &args)?;
                panes.start(Role::Host, home, &[line]).await?;
                panes.note_program(Role::Host, &exe_name()?).await?;
            }
        }
    }
    let up = until(patience(REPORT_WAIT), async || {
        if let Some(ts) = reported(ctx).await.filter(|ts| *ts >= since) {
            return Some(Ok(ts));
        }
        match start {
            true => panes.stopped(Role::Host).await.map(Err),
            false => None,
        }
    })
    .await;
    if let Some(Err(said)) = &up {
        let port = port_of(&ctx.cli.hub.clone().unwrap_or_default())?;
        return Err(stopped(ctx, Role::Host, said, port)?);
    }
    match up {
        Some(_) if start => say(good(format!("started the host of this machine ({name})"))),
        Some(_) => reports(),
        None => {
            return Err(Halt::failed(
                "the host has not reported",
                if panes.services.is_some() || service("host", &ctx.cli.instance).is_some() {
                    "`systemctl --user status 'agent-fleet-*'` says why"
                } else if panes.running(Role::Host) {
                    "read the pane `fleet host`: it says why"
                } else {
                    "a host runs on this computer and does not report: look where it was started"
                },
            ));
        }
    }
    Ok(())
}

/// Connected before the host starts, so that its first report has it.
fn connect(dir: &Path, choice: &Choice) -> Result<String> {
    if let Some((slug, checkout)) = &choice.repo {
        let (top, _) = setup::add_on(dir, slug, checkout, choice.no_forge, choice.server.as_ref())?;
        say(good(format!("connected {slug} ({})", top.display())));
        return Ok(slug.clone());
    }
    match choice.connected(fleet_config::registered(dir)?) {
        Some((slug, _)) => {
            say(good(format!("{slug} is connected")));
            Ok(slug)
        }
        None => Err(Halt::person(
            "no repository is named",
            "say which one: run `agent-fleet setup` in its checkout, or give \
             `--repo <owner/repo> --checkout <folder>`",
        )),
    }
}

/// After the way back the coordinator runs in a pane the host opened. Where `setup` had started
/// the one the move ended, in the pane `from`, its record names this one, so that `--remove`
/// still takes it away.
pub(crate) async fn follow_moved(ctx: &Ctx, from: &str, kind: &str) -> Result<()> {
    let made = Made::load(&ctx.paths.dir)?;
    if !made.pane(Role::Coordinator).is_some_and(|p| p.pane == from) {
        return Ok(());
    }
    let Some(socket) = herdr_socket(&made.session)? else {
        return Ok(());
    };
    let mux = Mux::herdr(socket);
    let name = Program::of(kind).context("an unknown program")?.process;
    let found = until(patience(PROGRAM_WAIT), async || {
        let listed = herdr_call(&mux, "agent.list", serde_json::json!({}))
            .await
            .ok()?;
        let pane = (listed["agents"].as_array()?.iter())
            .find(|a| a["name"] == crate::seat::COORDINATOR)?["pane_id"]
            .as_str()?
            .to_string();
        let now = read(&mux, &pane).await.ok()??;
        let program = child_named(&now, name)?;
        Some(MadePane {
            role: Role::Coordinator,
            pane,
            workspace: now.window.clone().unwrap_or_default(),
            shell: now.shell,
            program: Some(program),
            typed: false,
        })
    })
    .await;
    if let Some(found) = found {
        // Read again: the wait was long enough for another command to write it.
        let mut made = Made::load(&ctx.paths.dir)?;
        if moved(&mut made, from, found) {
            made.save(&ctx.paths.dir)?;
        }
    }
    Ok(())
}

/// Puts `to` in place of the coordinator recorded in the pane `from`; no other record is touched.
fn moved(made: &mut Made, from: &str, to: MadePane) -> bool {
    let ours = made.pane(Role::Coordinator).is_some_and(|p| p.pane == from);
    if ours {
        made.put(to);
    }
    ours
}

/// Whether the coordinator sits in a chat, so that `setup` starts none; an error while it is
/// on its way or nobody can tell.
fn seat_holds_it(data: &Path) -> Result<bool> {
    match crate::seat::read(data) {
        Read::Missing
        | Read::Seat(Seat {
            at: SeatAt::Home, ..
        }) => Ok(false),
        Read::Seat(Seat {
            at: SeatAt::Seated { .. },
            ..
        }) => Ok(true),
        Read::Seat(_) => Err(Halt::failed(
            "the coordinator is being moved: nothing was started",
            "wait a minute, then run `agent-fleet setup` again",
        )),
        Read::Unreadable(why) => Err(Halt::failed(
            format!("{why}: nothing was started"),
            "a newer agent-fleet may have written it: see `agent-fleet doctor`",
        )),
    }
}

/// The host and the hub serve a coordinator in a chat: they stay until it is back.
fn seat_lets_remove(data: &Path) -> Result<()> {
    match crate::seat::read(data) {
        Read::Missing
        | Read::Seat(Seat {
            at: SeatAt::Home, ..
        }) => Ok(()),
        Read::Seat(_) => bail!(
            "{}: nothing was taken away. {}, then run this again",
            crate::seat::MOVED,
            crate::seat::WAY_BACK
        ),
        Read::Unreadable(why) => {
            bail!("{why}: nothing was taken away; see `agent-fleet doctor`")
        }
    }
}

/// Waits until the host reports `slug`, and says so where that takes longer than [`report_look`]:
/// a host that runs reports a repository connected just now with its next heartbeat.
async fn served(ctx: &Ctx, slug: &str) {
    let name = ctx.host_name();
    let reported = async || {
        let s = state(ctx).await?;
        s.hosts
            .get(&name)?
            .repos
            .iter()
            .any(|r| r == slug)
            .then_some(())
    };
    let look = report_look();
    let mut seen = until(look, reported).await;
    if seen.is_none() {
        say(pending(format!(
            "waiting for this computer's host to report {slug}, up to a minute"
        )));
        seen = until(patience(REPORT_WAIT) - look, reported).await;
    }
    match seen {
        // Nothing for a person to do or to know.
        Some(()) => {}
        None => say(note(format!("the host does not report {slug} yet"))),
    }
}

/// Says before anything is handed out that it will only wait, where this computer's disk has no
/// room for an agent's tree. A notice: `setup` goes on.
async fn say_if_too_full(ctx: &Ctx, dir: &Path, slug: &str) {
    let Ok(repos) = fleet_config::registered(dir) else {
        return;
    };
    let Some(Ok((fleet, _))) = repos
        .get(slug)
        .map(|checkout| fleet_config::load(checkout, &ctx.cli.instance))
    else {
        return;
    };
    let now = state(ctx).await;
    if let Some(line) = now.and_then(|s| too_full_line(&fleet, &s, &ctx.host_name())) {
        say(note(line));
    }
}

fn too_full_line(fleet: &FleetConfig, state: &State, host: &str) -> Option<String> {
    let (free, needed) = spawn::too_full(fleet, state, host)?;
    Some(format!(
        "This computer is too full for a first agent: {:.1} GB of disk are free, {:.1} GB are \
         needed. What you ask for waits up to {} hours, and starts by itself if there is room \
         by then.",
        // Down and up: a disk a little short never reads as having what is needed.
        (free / 100_000_000) as f64 / 10.0,
        needed.div_ceil(100_000_000) as f64 / 10.0,
        queued::MAX_WAIT.num_hours()
    ))
}

async fn coordinator(
    ctx: &Ctx,
    dir: &Path,
    panes: &mut Panes,
    program: &'static str,
    slug: &str,
    person: bool,
) -> Result<()> {
    let (session, socket) = (panes.session.clone(), panes.socket.clone());
    let socket = socket.as_deref();
    let up = async || state(ctx).await?.coordinator().map(str::to_string);
    // Its chat said no: nothing is started beside it, and the run says what to do.
    let here = ctx.host_name();
    let refused = |s| crate::cli::coordinator_move::refused_here(&ctx.paths.dir, &s, &here);
    if state(ctx).await.is_some_and(refused) {
        return Err(chat::refused());
    }
    // The seat before the list: a seated chat that is not listed is still the coordinator.
    if seat_holds_it(&ctx.paths.dir)? {
        let open = crate::seat::app_open();
        let line = crate::seat::in_chat(open);
        say(if open { good(line) } else { fix(line) });
        return Ok(());
    }
    // The list may still hold the one from before a restart, of the computer or of its host
    // (#2498): the host takes it off once it can ask the multiplexer.
    if let Some(id) = up().await
        && gone_from_here(ctx, Some(&panes.mux), &panes.made, &id).await
    {
        say(pending(format!(
            "the list still names {id}, which no longer runs: waiting up to {} s for the host \
             to take it off",
            REPORT_WAIT.as_secs()
        )));
        let off = async || (up().await.as_ref() != Some(&id)).then_some(());
        if until(patience(REPORT_WAIT), off).await.is_none() {
            return Err(Halt::failed(
                "no coordinator runs, and the list still names the one from before",
                "run `agent-fleet setup` again in a few minutes, and look with `agent-fleet ps`",
            ));
        }
    }
    if let Some(id) = up().await {
        say(good(format!("the coordinator is up ({id})")));
        return record_coordinator(ctx, panes, program, &id).await;
    }
    // Before a pane is made: the start in it would refuse (#2409).
    if let Some(why) = crate::ended::unproved::refusal(&ctx.paths.dir) {
        return Err(Halt::failed_alone(
            why,
            "end what is named above, then run `agent-fleet setup` again",
        ));
    }
    let repos = fleet_config::registered(dir)?;
    let checkout = repos.get(slug).context("the repository is not connected")?;
    let folder = rotate::coordinator_folder(dir)?.unwrap_or_else(|| checkout.clone());
    let how = Program::of(program).map(|p| p.start.coordinator);
    // What the start itself answered when it failed.
    let mut failed = None;
    let (open, place) = to_open(&panes.mux, &session);
    if !panes.running(Role::Coordinator) {
        match coordinates(program, true) {
            Fit::Guarded => {}
            Fit::Warned(why) => say(note(why)),
            Fit::Refused(why) => {
                return Err(Halt::person(
                    why,
                    "install one of these, sign in there and run `agent-fleet setup` again",
                ));
            }
        }
        if matches!(how, Some(Coordinator::PromptFile)) && lean::root_would_ask_trust(&folder) {
            // With no herdr pane the host starts it, and it opens none that would ask.
            if socket.is_none() {
                return Err(Halt::person(
                    format!(
                        "{program} has not been told to trust {}, and only you can",
                        folder.display()
                    ),
                    format!(
                        "run `{}` once, accept its question about the folder and leave it",
                        lean::root_trust_command(&folder)
                    ),
                ));
            }
            say(note(format!(
                "{program} will ask whether to trust {}: the answer is yours. Run `{open}`, open \
                 the {place} `coordinator` and answer",
                folder.display()
            )));
        }
        // Its commands are this fleet's, also in a session that has another name (#2180).
        let named = (ctx.cli.instance != DEFAULT_INSTANCE)
            .then(|| ("AGENT_FLEET_INSTANCE".to_string(), ctx.cli.instance.clone()));
        let env: Vec<String> = fleet_env()
            .iter()
            .chain(&named)
            .map(|(k, v)| format!("export {}", sh_quote(&format!("{k}={v}"))))
            .collect();
        // A coordinator that was ended leaves its window behind.
        if let Some(old) = panes.made.pane(Role::Coordinator).cloned()
            && socket.is_none()
            && stands(&old, read(&panes.mux, &old.pane).await?.as_ref()) == Stands::Idle
        {
            close(&panes.mux, &old, || ()).await?;
        }
        match how {
            Some(Coordinator::PromptFile) if socket.is_some() => {
                let pane = panes.start(Role::Coordinator, &folder, &env).await?;
                if let Some(model) = fleet_config::coordinator_model(dir)? {
                    say_model(dir, &format!("the model `{model}`"));
                }
                let args = ["coordinator", program, "--pane", &pane];
                let ran = run_own(ctx, &folder, socket, &args);
                let exe = Program::of(program).map_or(program, |p| p.process);
                panes.note_program(Role::Coordinator, exe).await?;
                if let Err(e) = ran {
                    failed = Some(format!("{e:#}"));
                }
            }
            Some(Coordinator::Args(_)) => {
                let mut lines = env;
                lines.push(command_line(ctx, &["coordinator", program])?);
                panes.start(Role::Coordinator, &folder, &lines).await?;
                let exe = Program::of(program).map_or(program, |p| p.process);
                panes.note_program(Role::Coordinator, exe).await?;
            }
            // The host starts it, in a pane of its own.
            _ => {
                let (fleet, _) = fleet_config::load(checkout, &ctx.cli.instance)?;
                let wanted = fleet_config::coordinator_model(dir)?;
                let profile = strongest_profile(&fleet, program, wanted.as_deref())
                    .with_context(|| format!("no profile of {program} in fleet.toml"))?;
                if wanted.is_some() {
                    let model = fleet.profiles.get(&profile).and_then(|p| model_of(&p.args));
                    say_model(
                        dir,
                        &match model {
                            Some(m) => format!("the model `{m}` (profile `{profile}`)"),
                            None => {
                                format!("the profile `{profile}`, on {program}'s own default model")
                            }
                        },
                    );
                }
                let me = format!("agent:{}/{session}/me", ctx.host_name());
                let id = format!("agent:{}/{session}/coordinator", ctx.host_name());
                // Only one that was not there before this start is this start's.
                let was = state(ctx).await.is_none_or(|s| s.agents.contains_key(&id));
                say(pending(format!(
                    "waiting for this computer's host to start the coordinator, up to {} minutes",
                    SPAWN_WAIT.as_secs() / 60
                )));
                // A coordinator that is just starting is waited for, whoever asked for it. One
                // that waits in the queue for the spawn limits is not asked for again either.
                let under_way = state(ctx).await.and_then(|s| starting(&s, &id, Utc::now()));
                let (asked_at, mut sends) = (Utc::now(), false);
                let spawned = match under_way {
                    Some(request) => answered(ctx, &request).await,
                    None if queued_coordinator(ctx).await.is_some() => Ok(()),
                    None => {
                        sends = true;
                        run_own_within(
                            patience(SPAWN_WAIT),
                            ctx,
                            checkout,
                            socket,
                            &[
                                "spawn",
                                slug,
                                "--title",
                                "coordinator",
                                "--name",
                                "coordinator",
                                "--level",
                                "root-coordinator",
                                "--profile",
                                &profile,
                                "--reason",
                                "the coordinator's profile, chosen at setup",
                                "--as",
                                &me,
                            ],
                        )
                    }
                };
                // Which request was this command's own: `--remove` says so of its coordinator.
                if sends && let Some(s) = state(ctx).await {
                    let mine = s
                        .spawns
                        .iter()
                        .find(|(_, s)| s.by == me && s.request.agent == id && s.since >= asked_at);
                    if let Some((request, _)) = mine {
                        panes.made.asked = Some(request.clone());
                        panes.made.save(&ctx.paths.dir)?;
                    }
                }
                let queued = queued_coordinator(ctx).await;
                if let Some(reason) = &queued {
                    say(pending(format!(
                        "the coordinator is not started yet: {reason}. It waits in the queue"
                    )));
                }
                let ours = state(ctx).await.is_some_and(|s| asked_by(&s, &id, &me));
                if !was && queued.is_none() && ours {
                    let exe = Program::of(program).map_or(program, |p| p.process);
                    // A start that failed may have left no agent to wait for.
                    let wait = if spawned.is_ok() {
                        patience(PROGRAM_WAIT)
                    } else {
                        Duration::ZERO
                    };
                    panes.note_opened(ctx, &id, exe, wait).await?;
                }
                if let Err(e) = spawned {
                    failed = Some(format!("{e:#}"));
                }
            }
        }
    }
    let id = format!("agent:{}/{session}/coordinator", ctx.host_name());
    let left = pending_spawn(ctx, &id).await.map(|_| {
        "The request for it stays with the hub for up to 15 minutes, and the host may still \
         start the coordinator: look with `agent-fleet setup --check` in a few minutes before \
         you run `agent-fleet setup` again, which waits for that request and asks no second"
    });
    let no_host = || {
        Halt::failed(
            "no host runs on this computer, so the coordinator is not coming up",
            left.unwrap_or("run `agent-fleet setup` again"),
        )
    };
    if up().await.is_none() && host_gone(ctx).await? {
        return Err(no_host());
    }
    let queued = queued_coordinator(ctx).await.is_some();
    let wait = match failed.as_deref() {
        Some(e) if session::name_taken(e) => Duration::ZERO,
        // No pane asks anybody anything while the spawn waits in the queue.
        _ if person && !queued => ROLE_WAIT_PERSON,
        _ => role_wait(),
    };
    if queued && up().await.is_none() {
        say(pending(format!(
            "waiting up to {} s in case it can start",
            wait.as_secs()
        )));
    } else if !wait.is_zero() && up().await.is_none() {
        say(pending(for_its_role(wait, &open, place)));
    }
    // While it is queued, the wait is for its turn. One that leaves the queue with a start has
    // that start still ahead, and a pane that may ask a person: it gets a wait of its own, once.
    let first = until(wait, async || match up().await {
        Some(id) => Some(Some(id)),
        None => (queued && out_of_queue(ctx, &id).await).then_some(None),
    })
    .await;
    let found = match first {
        Some(None) => {
            let wait = if person {
                ROLE_WAIT_PERSON
            } else {
                left_queue_wait()
            };
            say(pending(format!(
                "the coordinator left the queue: {}",
                for_its_role(wait, &open, place)
            )));
            until(wait, up).await
        }
        other => other.flatten(),
    };
    match found {
        Some(id) => {
            say(good(format!("the coordinator is up ({id})")));
            record_coordinator(ctx, panes, program, &id).await?;
        }
        None => {
            let mut look = format!(
                "look at its pane (`{open}`, {place} `coordinator`). A sign-in or a question \
                 about the folder is yours to answer"
            );
            if !person {
                look.push_str(&format!(
                    "\nIf you run this for somebody, tell them to run `{open}`, open the {place} \
                     `coordinator` and answer what it asks"
                ));
            }
            if let Some(reason) = queued_coordinator(ctx).await {
                return Err(Halt::failed(
                    format!("the coordinator is not started yet: {reason}"),
                    "the host starts it by itself when that is over (it retries for up to 2 h): \
                     look with `agent-fleet setup --check`",
                ));
            }
            // The host may have ended while this waited.
            if host_gone(ctx).await? {
                return Err(no_host());
            }
            // What the start answered says more than whether its pane still runs.
            if let Some(e) = failed {
                let next = match session::name_taken(&e) {
                    true => "end that agent, or move this fleet to another session: run \
                             `agent-fleet setup --remove`, then `agent-fleet setup --session <name>`"
                        .to_string(),
                    false => left.map_or(look, str::to_string),
                };
                let why = session::why(&e, &panes.session);
                return Err(Halt::failed(
                    format!("the coordinator could not be started: {why}"),
                    next,
                ));
            }
            let what = "the coordinator has not taken its role";
            // A pane setup typed into whose program has ended asks nobody anything.
            let ended = panes.made.pane(Role::Coordinator).is_some() && {
                !panes.running(Role::Coordinator)
            };
            return Err(match ended {
                true => Halt::failed(what, look),
                false => Halt::person(what, look),
            });
        }
    }
    Ok(())
}

/// The end of a good run: the board opens signed in. For a person at the terminal it is `ui`;
/// for an agent it opens once, and the token stays out of its output.
async fn show_board(ctx: &Ctx, url: &str, person: bool) -> Result<()> {
    println!();
    if person {
        remote_board::show(ctx, url).await?;
        if remote_board::screen_here() {
            board::remember(&ctx.paths.dir);
        }
        return Ok(());
    }
    let said = board::open_once(&ctx.paths.dir, remote_board::screen_here(), async || {
        // As `ui` opens it: its error names the token file, so it is not passed on.
        match read_token(ctx) {
            Ok(t) => open_board(url, &t, &ctx.cli.instance).await.is_ok(),
            Err(_) => false,
        }
    })
    .await;
    println!("{}", named(said));
    Ok(())
}

/// `agent-fleet setup`. `agents` and `missing` are what the check found. A run that stops says
/// what failed, what is on the computer and what to do, and writes that it stopped.
pub(crate) async fn run(
    mut ctx: Ctx,
    dir: &Path,
    answers: Answers,
    agents: Vec<Found>,
    missing: Vec<setup::Missing>,
) -> Result<()> {
    // Only read until something is to change.
    ctx.cli.hub = Some(hub_url(&ctx, answers.port));
    let (journal, done) = match Journal::open(&ctx.paths.dir) {
        Ok(mut journal) => {
            let done = steps(&ctx, dir, answers, agents, missing, &mut journal).await;
            (Some(journal), done)
        }
        Err(e) => (None, Err(e)),
    };
    if let Err(e) = done {
        stop::report(&ctx, dir, journal.as_ref(), e).await;
        std::process::exit(1);
    }
    Ok(())
}

/// Says once in a run that the limits the person switched on do not hold. That nobody asked for any,
/// the default, is left to `setup --check` and `doctor`.
pub(super) fn say_limits(ctx: &Ctx) {
    static SAID: AtomicBool = AtomicBool::new(false);
    if SAID.swap(true, Relaxed) {
        return;
    }
    let config = fleet_config::machine_dir(&ctx.cli.instance);
    if let Some(line) = crate::limits::warning_line(config.as_deref()) {
        say(note(line));
    }
}

async fn steps(
    ctx: &Ctx,
    dir: &Path,
    mut answers: Answers,
    agents: Vec<Found>,
    missing: Vec<setup::Missing>,
    journal: &mut Journal,
) -> Result<()> {
    let person = remote_board::person_reads();
    let said = |what| answers.agreed.contains(&what);
    if said(Agreed::CoordinatorInT3Code) && said(Agreed::CoordinatorInHerdr) {
        return Err(Halt::failed(
            "`coordinator-in-t3code` and `coordinator-in-herdr` were both said, and only one can \
             be meant; nothing was changed",
            "give one of them",
        ));
    }
    // Before anything starts: the file may name another multiplexer than the usual one.
    let kind = multiplexer_of(dir)?;
    let before = Made::load(&ctx.paths.dir)?;
    if run::stands(&ctx.paths.dir)? == At::Removing {
        return Err(Halt::failed(
            "`setup --remove` was begun and not finished; nothing was started",
            "run `agent-fleet setup --remove` again",
        ));
    }
    if before.mux.is_some_and(|was| was != kind) && !before.panes.is_empty() {
        return Err(Halt::failed(
            "fleet.toml names another multiplexer than the one setup's panes are in",
            "run `agent-fleet setup --remove` first",
        ));
    }
    // A host keeps the hub it started with: before anything is started or written.
    moved_hub::refuse(ctx, answers.port.is_some()).await?;
    // Without these nothing can start; the rest is said and left to the person.
    let (needed, mut rest): (Vec<_>, Vec<_>) = missing
        .into_iter()
        .partition(|(p, _)| !matches!(*p, "gh" | "lsof"));
    let mut lacks: Vec<String> = needed.into_iter().map(|(_, line)| line).collect();
    if agents.is_empty() {
        lacks.push(format!(
            "no agent program is installed: install one of {}",
            crate::program::offered().join(", ")
        ));
    }
    if !lacks.is_empty() {
        return Err(Halt::person(
            "this computer lacks what the fleet needs",
            lacks.join("\n"),
        ));
    }
    let running = !matches!(hub_says(ctx).await, HubSays::Down);
    // Nothing of a fleet is here yet: only such a one is offered the chat, and stopped for a yes.
    let new = !running
        && before.panes.is_empty()
        && fleet_config::registered(dir).unwrap_or_default().is_empty()
        && matches!(crate::seat::read(&ctx.paths.dir), Read::Missing);
    if new && answers.agreed.contains(&Agreed::Services) {
        answers.service = true;
    }
    if let Some(word) = answers.merges.as_deref().filter(|_| !new) {
        merge_mode::persons_alone(ctx, word).await?;
    }
    if migrate::wanted(run::stands(&ctx.paths.dir)?, &answers, &before, running) {
        merge_mode::not_with_a_move(answers.merges.as_deref())?;
        migrate::run(ctx, dir, kind, &answers, person).await?;
        say_limits(ctx);
        let coordinator = coordinator_program(ctx).await;
        chat::say_later(&ctx.paths.dir, kind, coordinator.as_deref(), false);
        if answers.test {
            println!(
                "{}",
                named("The last test is not part of a move: run `agent-fleet setup --test` now.")
            );
        }
        return Ok(());
    }
    // As given on the command line: a yes typed at a question below is added to them.
    let agreed = !answers.agreed.is_empty();
    let services = wants_services(ctx, &mut answers, kind, &before, running, person, new)?;
    let choice = choose(dir, &answers, &agents, person)?;
    let registered = fleet_config::registered(dir).unwrap_or_default();
    let connects = (choice.repo.as_ref()).is_some_and(|(slug, _)| !registered.contains_key(slug));
    // The session of this machine's coordinator, when the hub answers and knows one.
    let state = state(ctx).await;
    let running = state
        .as_ref()
        .and_then(|s| agent_id::agent_place(s.coordinator()?))
        .filter(|(host, _)| *host == ctx.host_name())
        .map(|(_, session)| session);
    let coordinated = running.is_some();
    let session = session_of(dir, &answers, &before, running, kind, &ctx.cli.instance);
    check_named(dir, answers.session.as_deref())?;
    check_session(ctx, kind, &session, &before).await?;
    // A new fleet's agent gets them from `before_a_new_fleet`: inside its one stop, if it has one.
    if connects && (person || !new) {
        say_cleans();
    }
    if new {
        let gh = rest
            .iter()
            .any(|(program, line)| *program == "gh" && line.contains("login"));
        before_a_new_fleet(
            ctx,
            dir,
            &mut answers,
            &choice,
            kind,
            &session,
            gh,
            &agents,
            person,
        )?;
    } else {
        if let Some(open) = &choice.open {
            return Err(Halt::before_anything(
                "setup has changed nothing",
                format!(
                    "Show this to the person and ask. Do not answer for them.\n{}\nThe command \
                     below does not have their answer yet: add it at its end.",
                    open.said()
                ),
                same_command(&ctx.cli.instance, &ctx.paths.dir, answers.merges.as_deref()),
            ));
        }
        // A fleet that runs is moved by its person alone, and no word here moves it.
        if answers.agreed.contains(&Agreed::CoordinatorInT3Code)
            && !run::said_yes(&ctx.paths.dir, Agreed::CoordinatorInT3Code)?
        {
            // Not written down: the end of the run says how the person moves it.
            answers.agreed.retain(|a| *a != Agreed::CoordinatorInT3Code);
        }
    }
    let pause = Pause {
        person,
        asked: ASKED.load(Relaxed),
        agreed,
        host: host_runs(&ctx.paths.dir)?,
        again: run::earlier(&ctx.paths.dir)?,
    };
    if connects && pause.due() {
        wait_for_enter()?;
    }
    let found: Vec<&str> = agents.iter().map(|a| a.kind).collect();
    // Before a hub or a host: a host that finds no line and cannot write one does not start.
    if let Err(e) = since::setup_begins(&ctx.paths.dir) {
        return Err(match e.downcast::<since::Unwritten>() {
            Ok(e) => Halt::failed(e.why, e.way_out),
            Err(e) => e,
        });
    }
    crate::connected::mend(&ctx.cli.instance, &ctx.paths.dir)?;
    std::fs::create_dir_all(&ctx.paths.dir)
        .with_context(|| format!("create {}", ctx.paths.dir.display()))?;
    journal.begin()?;
    if new {
        run::note_first_end(&ctx.paths.dir, true)?;
    }
    journal.agreed(&answers.agreed)?;
    // A step that needs a yes has asked for it above.
    journal.reached(Step::Agreed)?;
    // A coordinator that runs has had its answers. One in a pane of an earlier run asks there,
    // and an answer given elsewhere would not close its question.
    let in_pane = before
        .pane(Role::Coordinator)
        .and_then(|p| p.program)
        .is_some_and(|p| p.alive());
    if !coordinated && !in_pane {
        let merges = answers.merges.as_deref();
        trust_first(
            dir,
            &ctx.paths.dir,
            &choice,
            &ctx.cli.instance,
            merges,
            person,
        )?;
    }
    journal.doing = Step::HubUp;
    let written = setup::init(dir, &found)?;
    let merges = answers.merges.as_deref();
    let merge_mode = merge_mode::write(dir, merges, new)?;
    let new: Vec<PathBuf> = written
        .into_iter()
        .filter_map(|(file, wrote)| wrote.then_some(file))
        .collect();
    journal.wrote(&new)?;
    let wrote = !new.is_empty();
    say(good(match wrote {
        true => format!("wrote the settings in {}", dir.display()),
        false => format!("kept the settings in {}", dir.display()),
    }));
    let url = ctx.cli.hub.clone().unwrap_or_default();
    let mut made = Made::load(&ctx.paths.dir)?;
    made.session = session.clone();
    made.mux = Some(kind);
    let path = match services {
        true => Some(service_path(ctx)?),
        false => None,
    };
    if let (Some(path), MuxKind::Tmux) = (&path, kind) {
        let unit = tmux_unit(ctx, path, &session)?;
        units::start(&ctx.paths.dir, &ctx.cli.instance, &unit)?;
        say(good("tmux's server is a service"));
    }
    let (mux, socket) = multiplexer(ctx, kind, &session, &mut made).await?;
    let mut panes = Panes {
        mux,
        made,
        data_dir: ctx.paths.dir.clone(),
        session,
        socket,
        services: path,
    };
    let home = std::env::var_os("HOME").map_or_else(|| dir.to_path_buf(), PathBuf::from);
    hub(ctx, &mut panes, &home).await?;
    journal.reached(Step::HubUp)?;
    journal.doing = Step::Connected;
    // Connecting may change a settings file: one still as setup left it is listed anew.
    let ours = journal.unchanged()?;
    let slug = connect(dir, &choice)?;
    if forge::no_connected_repo_on_github() {
        rest.retain(|(program, _)| *program != "gh");
    }
    if kind == MuxKind::Tmux {
        setup::name_session(dir, &panes.session)?;
    }
    journal.wrote(&ours)?;
    journal.doing = Step::HostUp;
    host(ctx, &mut panes, &home).await?;
    journal.reached(Step::HostUp)?;
    journal.doing = Step::Connected;
    served(ctx, &slug).await;
    say_if_too_full(ctx, dir, &slug).await;
    journal.reached(Step::Connected)?;
    journal.doing = Step::CoordinatorUp;
    coordinator(ctx, dir, &mut panes, choice.program, &slug, person).await?;
    journal.reached(Step::CoordinatorUp)?;
    let not_moved = chat::move_in(ctx).await?;
    let at_boot = match panes.services {
        Some(_) => Some(units::linger(&ctx.paths.dir, say)?),
        None => None,
    };
    let wanted = proof::Wanted {
        agreed: answers.agreed.contains(&Agreed::TestTask),
        asked: answers.test,
        again: answers.again,
    };
    let tested = proof::settled(&ctx.paths.dir, journal, &wanted)?;
    say_limits(ctx);
    let repos = fleet_config::registered(dir)?;
    let checkout = repos
        .get(&slug)
        .context("the repository is not connected")?;
    let (now, here) = (self::state(ctx).await, ctx.host_name());
    let about = merge_mode::About {
        dir,
        repo: &slug,
        checkout,
        state: now.as_ref(),
        here: &here,
    };
    for line in merge_mode::said(merge_mode, &about) {
        say(line);
    }
    if let Some(line) = closing::unproven(dir, &slug).await {
        say(line);
    }
    for line in elsewhere::server_lines(dir, &slug).await? {
        say(line);
    }
    let first_end = run::first_end_due(&ctx.paths.dir)?;
    if chat::seated(&ctx.paths.dir) {
        println!("{}", chat::SEATED);
    }
    show_board(ctx, &url, person).await?;
    // Read anew: a move into T3 Code may have changed it since it was seen up.
    let up = (self::state(ctx).await).is_some_and(|s| s.coordinator().is_some());
    if let Some(line) = board::talk(up, chat::home(&ctx.paths.dir)) {
        println!("{line}");
    }
    println!();
    let signed_out: Vec<&str> = agents
        .iter()
        .filter(|a| a.signed_in == Some(false))
        .map(|a| a.kind)
        .collect();
    if !rest.is_empty() || !signed_out.is_empty() {
        println!("Still for you:");
        for (_, line) in &rest {
            println!("  {line}");
        }
        for kind in signed_out {
            println!("  sign in to {kind}");
        }
        println!();
    }
    println!(
        "Workers run without asking: read {}/fleet.toml.",
        dir.display()
    );
    if chat::seated(&ctx.paths.dir) {
        println!("{}", named(chat::IN_CHAT));
    } else {
        println!("{}", named(after_restart(at_boot, kind)));
    }
    let coordinator = coordinator_program(ctx).await;
    let coordinator = coordinator.as_deref().unwrap_or(choice.program);
    chat::say_later(&ctx.paths.dir, kind, Some(coordinator), not_moved);
    println!(
        "{}",
        named("To take away what setup started, run `agent-fleet setup --remove`.")
    );
    if at_boot.is_some() && std::env::var_os("SSH_AUTH_SOCK").is_some() {
        println!("The services do not have the keys of your ssh agent after a restart.");
    }
    if first_end {
        println!("\n{}", closing::IMPROVEMENTS);
        run::note_first_end(&ctx.paths.dir, false)?;
    }
    // Last: a test that does not pass leaves nothing else unsaid or undone.
    if !tested {
        proof::run(ctx, journal, &slug, checkout, wanted).await?;
    }
    Ok(())
}

/// The `PATH` the services get, written down with them.
fn service_path(ctx: &Ctx) -> Result<String> {
    let (path, asked) = units::login_path();
    if !asked {
        say(note(format!(
            "your login shell did not say its PATH: the services get {path}"
        )));
    }
    run::change_services(&ctx.paths.dir, |s| s.path.clone_from(&path))?;
    Ok(path)
}

/// `at_boot`: `None` with no services, else whether they start with the computer.
fn after_restart(at_boot: Option<bool>, kind: MuxKind) -> &'static str {
    match (at_boot, kind) {
        (None, _) => {
            "After a restart of this machine, run `agent-fleet setup` again: it brings the fleet \
             back."
        }
        (Some(true), MuxKind::Tmux) => {
            "After a restart of this computer the hub, the host and tmux come back by themselves. \
             The coordinator does not yet: run `agent-fleet setup` again."
        }
        (Some(true), _) => {
            "After a restart of this computer the hub and the host come back by themselves. The \
             agents do not yet: one that herdr brings back runs without the fleet's settings."
        }
        (Some(false), _) => {
            "After a restart of this computer the services come back when you sign in."
        }
    }
}

/// Text another program wrote, as one line that draws nothing.
fn visible_line(s: &str) -> String {
    crate::ui::visible(s).replace('\n', "⟨U+000A⟩")
}

/// An agent that keeps `--remove` from taking anything away.
struct InTheWay<'a> {
    id: &'a str,
    host: &'a str,
    /// The session its id names.
    session: &'a str,
    /// Its pane, when it is on this computer.
    pane: Option<&'a str>,
    here: bool,
}

/// What a person does about `agents`. With a coordinator up they ask it: `agent-fleet retire`
/// writes in an agent's name, and a person's shell has none. Without one, `close` gives the
/// command that ends the agent in `pane`.
fn how_to_end(
    agents: &[InTheWay<'_>],
    coordinator: bool,
    attach: &str,
    close: &dyn Fn(&str, &str) -> Option<String>,
) -> Vec<String> {
    let name = |a: &InTheWay<'_>| visible_line(agent_id::short(a.id));
    if coordinator {
        let mut lines = vec![format!(
            "To end an agent, open the coordinator (`{attach}`) and type to it:"
        )];
        lines.extend(
            agents
                .iter()
                .map(|a| format!("  End the agent {}, then tell me.", name(a))),
        );
        lines.push("Then run `agent-fleet setup --remove` again.".to_string());
        return lines;
    }
    let mut lines = vec![
        "No coordinator is up. Each command below ends that agent; its folder, with its work, \
         stays. Then run `agent-fleet setup --remove` again."
            .to_string(),
    ];
    // No comment behind a command: zsh, typed at, takes `#` for one more argument.
    for a in agents {
        match a.pane {
            Some(pane) => match close(a.session, pane) {
                Some(command) => {
                    lines.push(format!("  {}:", name(a)));
                    lines.push(format!("    {command}"));
                }
                None => lines.push(format!(
                    "  {}: it runs in the session `{}`, not where setup works, end it there",
                    name(a),
                    visible_line(a.session)
                )),
            },
            None if a.here => lines.push(format!("  {}: it has no pane to close", name(a))),
            None => lines.push(format!(
                "  {}: it runs on {}, end it there",
                name(a),
                visible_line(a.host)
            )),
        }
    }
    lines
}

/// Ends the process while the hub names agents. `ours`: the pane of the coordinator that `setup`
/// started, which does not count. `attach`: the command that opens the multiplexer. `close`: the
/// command that closes the place of one pane.
async fn refuse_with_agents(
    ctx: &Ctx,
    ours: Option<&str>,
    attach: &str,
    close: &dyn Fn(&str, &str) -> Option<String>,
) -> Result<()> {
    let known = state(ctx).await;
    if known.is_none() {
        println!(
            "The hub does not answer, so whether agents run is not known. Agents have panes of \
             their own, which stay."
        );
    }
    if let Some(s) = known {
        let fleets = other_fleets(ctx).await?;
        let host = ctx.host_name();
        let others: Vec<&str> = s
            .agents
            .iter()
            .filter(|(_, a)| !(a.host == host && ours.is_some() && a.pane.as_deref() == ours))
            .map(|(id, _)| id.as_str())
            .filter(|id| !session::another_fleets(id, &s, &fleets))
            .collect();
        if !others.is_empty() {
            println!("The fleet runs agents, so nothing was taken away:");
            for id in &others {
                println!("  {}", visible_line(id));
            }
            // `retire` refuses the coordinator, so it is never named for it.
            let coordinator = s.coordinator().filter(|c| others.contains(c));
            let agents: Vec<InTheWay<'_>> = others
                .iter()
                .filter(|id| s.coordinator() != Some(**id))
                .filter_map(|id| {
                    let agent = s.agents.get(id)?;
                    let here = agent.host == host;
                    Some(InTheWay {
                        id,
                        host: &agent.host,
                        session: agent_id::agent_place(id).map_or("", |(_, session)| session),
                        pane: agent.pane.as_deref().filter(|_| here),
                        here,
                    })
                })
                .collect();
            if !agents.is_empty() {
                for line in how_to_end(&agents, s.coordinator().is_some(), attach, close) {
                    println!("{}", named(&line));
                }
            }
            if coordinator.is_some() {
                println!(
                    "{}",
                    named(&format!(
                        "`setup` has no record that it started this coordinator, so end it \
                         yourself: run `{attach}`, go to the coordinator and end its program \
                         (`/exit` in Claude Code). When `agent-fleet ps` no longer names it, run \
                         this again."
                    ))
                );
            }
            std::process::exit(1);
        }
    }
    Ok(())
}

/// Takes the lock of the move and writes down that everything is being taken away, so that a
/// removal broken off is never finished as a running fleet.
fn removing(data_dir: &Path) -> Result<crate::lock::Held> {
    let held = run::move_lock(data_dir)?;
    let attempt = run::take_over(data_dir)?;
    run::enter(data_dir, attempt, At::Removing)?;
    Ok(held)
}

/// Removes the services, and notes the host ended when its unit's stop ended it: not one that was
/// gone before, as the note would cover a host that somebody else started and that holds no lock.
fn remove_services(ctx: &Ctx) -> Result<()> {
    let had = !run::services(&ctx.paths.dir)?.units.is_empty();
    let ran = had && host_runs(&ctx.paths.dir)?;
    units::remove(&ctx.paths.dir, &ctx.cli.instance, say)?;
    if ran && !host_runs(&ctx.paths.dir)? {
        note_host_ended(&ctx.paths.dir)?;
    }
    Ok(())
}

fn take_skill_away(ctx: &Ctx) -> Result<()> {
    for line in skill::take_away(&ctx.paths.dir)? {
        println!("{line}");
    }
    Ok(())
}

/// The coordinator `--remove` is about to close, so that a person who was handed it, or started
/// it, can tell which one goes. What no record says is said as unknown.
fn which(
    state: Option<&State>,
    made: &Made,
    pane: &MadePane,
    id: &str,
    place: &str,
    label: Option<String>,
    attach: &str,
) -> String {
    // The name is the agent's only when the hub has it in this very pane.
    let known = state
        .filter(|s| s.agents.get(id).and_then(|a| a.pane.as_deref()) == Some(pane.pane.as_str()));
    let name = known.map_or("unknown", |_| id);
    // Any program can name a window, and the hub holds an actor id to its prefix only: neither
    // may draw over the question.
    let shown = visible_line;
    let sits = match label {
        Some(label) => format!("{place} `{}`", shown(&label)),
        None => format!("a {place} of unknown name"),
    };
    let since = pane.program.map_or_else(
        || "unknown".to_string(),
        |p| {
            let at = p.started.format("%Y-%m-%d %H:%M UTC");
            format!("{at}, {} ago", crate::ui::ago(Utc::now(), p.started))
        },
    );
    let asked = match known.and_then(|s| start_of(s, id)) {
        _ if pane.typed => "setup started it".to_string(),
        Some((request, _)) if made.asked.as_ref() == Some(request) => "setup started it".into(),
        // This fleet's own `/me` is `setup` and a person at this computer alike.
        Some((_, spawn)) if id.strip_suffix("coordinator") == spawn.by.strip_suffix("me") => {
            "started from this computer, by setup or by hand: which of the two is not recorded"
                .into()
        }
        Some((_, spawn)) => format!("{} asked for it", shown(&spawn.by)),
        None => "who asked for it: unknown".into(),
    };
    format!("The coordinator: {name}\n  in {sits} (`{attach}`)\n  running since {since}\n  {asked}")
}

/// What the multiplexer calls the window or workspace `pane` is in.
async fn label_of(mux: &Mux, pane: &MadePane) -> Option<String> {
    if matches!(mux, Mux::Tmux(_)) {
        let pane = json!({ "pane_id": pane.pane });
        let got = herdr_call(mux, "pane.window_name", pane).await.ok()?;
        return got["window_name"].as_str().map(str::to_string);
    }
    let list = herdr_call(mux, "workspace.list", json!({})).await.ok()?;
    let mut all = list["workspaces"].as_array()?.iter();
    let found = all.find(|w| w["workspace_id"] == pane.workspace.as_str())?;
    found["label"].as_str().map(str::to_string)
}

/// The last words of `--remove`: what stays, and where Homebrew installed the program, how it goes.
fn kept(settings: &Path, data: &Path, brew: bool) -> String {
    let mut out = format!(
        "\nKept: the settings in {}, the log and token in {}, and every worktree.",
        settings.display(),
        data.display()
    );
    if brew {
        out.push_str("\nTo take the program off this computer too: brew uninstall agent-fleet");
    }
    out
}

/// `agent-fleet setup --remove`.
pub(crate) async fn remove(mut ctx: Ctx, dir: &Path) -> Result<()> {
    seat_lets_remove(&ctx.paths.dir)?;
    let mut made = Made::load(&ctx.paths.dir)?;
    // Only a host that ran as this began may be noted as one that this run ended.
    let host = made.pane(Role::Host).and_then(|p| p.program);
    let host_ran = host.is_some_and(Proven::alive);
    let stays = || {
        let brew = crate::cmdline::homebrew().is_some();
        println!("{}", kept(dir, &ctx.paths.dir, brew));
        if let Some(line) = still::removed(&ctx.cli.instance, &ctx.paths.dir)? {
            println!("{line}");
        }
        Ok(())
    };
    if made.panes.is_empty() && made.server.is_none() {
        take_skill_away(&ctx)?;
        if run::services(&ctx.paths.dir)?.units.is_empty() {
            println!("setup made no pane or server here: nothing to take away.");
        } else {
            let kind = match made.mux {
                Some(kind) => kind,
                None => multiplexer_of(dir)?,
            };
            let attach = match kind {
                MuxKind::Tmux => format!("tmux -L agent-fleet-{} attach", ctx.cli.instance),
                _ => "herdr".to_string(),
            };
            let answers = Answers::default();
            let ours = session_of(dir, &answers, &made, None, kind, &ctx.cli.instance);
            let shut = |session: &str, pane: &str| {
                close_command(kind, &ctx.cli.instance, &ours, session, pane)
            };
            refuse_with_agents(&ctx, None, &attach, &shut).await?;
            let _moving = removing(&ctx.paths.dir)?;
            remove_services(&ctx)?;
            run::forget_shift(&ctx.paths.dir)?;
        }
        return stays();
    }
    ctx.cli.hub = Some(hub_url(&ctx, None));
    let kind = match made.mux {
        Some(kind) => kind,
        None => multiplexer_of(dir)?,
    };
    let session = made.session.clone();
    let socket = match kind {
        MuxKind::Herdr => herdr_socket(&session)?,
        _ => None,
    };
    // A herdr server that is down took its panes with it.
    let mux = match (kind, &socket) {
        (MuxKind::Herdr, None) => None,
        _ => Some(mux::for_host(
            kind,
            socket.clone(),
            &ctx.cli.instance,
            &session,
            None,
        )?),
    };
    let at = async |pane: &MadePane| -> Result<Stands> {
        Ok(match &mux {
            Some(mux) => stands(pane, read(mux, &pane.pane).await?.as_ref()),
            None => Stands::Gone,
        })
    };
    let ours = match made.pane(Role::Coordinator) {
        Some(pane) if at(pane).await? == Stands::Running => Some(pane.pane.clone()),
        _ => None,
    };
    let attach = match &mux {
        Some(mux) => to_open(mux, &session).0,
        None => herdr_command(&session),
    };
    let shut = |its: &str, pane: &str| close_command(kind, &ctx.cli.instance, &session, its, pane);
    refuse_with_agents(&ctx, ours.as_deref(), &attach, &shut).await?;
    if let Some(pane) = made.pane(Role::Coordinator).filter(|_| ours.is_some()) {
        let id = format!("agent:{}/{session}/coordinator", ctx.host_name());
        let (place, label) = match &mux {
            Some(mux) => (to_open(mux, &session).1, label_of(mux, pane).await),
            None => ("window", None),
        };
        let now = state(&ctx).await;
        println!(
            "{}",
            which(now.as_ref(), &made, pane, &id, place, label, &attach)
        );
        if !remote_board::person_reads() {
            println!(
                "The coordinator still runs. Closing it takes a yes typed in a terminal: nothing \
                 was taken away."
            );
            std::process::exit(1);
        }
        let said = ask("The coordinator is running. Close it (yes/no)", "no")?;
        if said != "yes" {
            println!("Nothing was taken away.");
            std::process::exit(1);
        }
    }
    // A record of an older `setup` names no tmux server: it is the one a proven pane is in.
    if let Some(mux) = mux.as_ref().filter(|_| kind == MuxKind::Tmux)
        && made.tmux.is_none()
    {
        for pane in &made.panes {
            if matches!(at(pane).await?, Stands::Running | Stands::Idle) {
                made.tmux = tmux_server(mux).await;
                made.save(&ctx.paths.dir)?;
                break;
            }
        }
    }
    let _moving = removing(&ctx.paths.dir)?;
    // The coordinator first and the hub last: each can still report its end. The coordinator's is
    // said by the host, which hears of the close a moment later, so it is waited for, there and in
    // the local copy (#1901).
    let mut panes = made.panes.clone();
    panes.sort_by_key(|p| match p.role {
        Role::Coordinator => 0,
        Role::Host => 1,
        Role::Hub => 2,
    });
    let mut kept = Vec::new();
    // Whether the multiplexer asked is the one the record is of.
    let mut closed = false;
    for pane in &panes {
        let name = pane.role.name();
        // Read again right before it is closed: the question waits as long as the person does.
        match at(pane).await? {
            Stands::Running | Stands::Idle => {
                if let Some(mux) = &mux {
                    let slow = || {
                        say(pending(format!(
                            "the {name} takes a while to end: waiting up to a minute"
                        )));
                    };
                    // Asked before the close: what the host says of it comes after this.
                    let host_lives = || {
                        host.is_some_and(Proven::alive)
                            || host_runs(&ctx.paths.dir).unwrap_or(false)
                    };
                    let down = match pane.role == Role::Coordinator && host_lives() {
                        true => down_to_come(&ctx, &pane.pane).await,
                        false => None,
                    };
                    if let Err(e) = close(mux, pane, slow).await {
                        // Agents' worktrees stand grouped under the coordinator's workspace.
                        if !format!("{e:#}").contains("confirmation_required") {
                            return Err(e);
                        }
                        let list = herdr_call(mux, "workspace.list", json!({})).await;
                        let list = list.unwrap_or_default();
                        let herdr = herdr_command(&session);
                        for line in grouped_under(&list, &pane.workspace, &herdr, name) {
                            println!("{line}");
                        }
                        std::process::exit(1);
                    }
                    closed = true;
                    say(good(format!("closed the {name}'s pane")));
                    if let Some(down) = down {
                        let end = until_said_down(&ctx, &down, host_lives).await;
                        if let Some(line) = end.line(&ctx) {
                            say(fyi(line));
                        }
                    }
                }
            }
            Stands::Gone => say(good(format!("the {name}'s pane is gone already"))),
            Stands::Changed => {
                say(note(format!(
                    "left pane {}: it no longer holds what setup started for the {name}; close \
                     it yourself if it is not in use",
                    pane.pane
                )));
                kept.push(pane.role);
            }
        }
        // Ended here: a host of 0.1.3 and older leaves no other proof. One that was gone before
        // gets no note, or it would cover a host started by hand.
        if pane.role == Role::Host && host_ran && pane.program.is_some_and(|p| !p.alive()) {
            note_host_ended(&ctx.paths.dir)?;
        }
    }
    made.panes.retain(|p| kept.contains(&p.role));
    if let Some(server) = made.server.filter(|p| p.alive()) {
        let empty = match &mux {
            Some(m) => herdr_call(m, "workspace.list", json!({}))
                .await
                .is_ok_and(|w| w["workspaces"].as_array().is_some_and(Vec::is_empty)),
            None => false,
        };
        if empty {
            let mut c = herdr_cli(&session);
            c.args(["server", "stop"]);
            kill::limited_sync(c, ASK_LIMIT).context("herdr server stop")?;
            say(good("stopped the herdr server"));
            made.server = None;
        } else {
            say(fyi(format!(
                "left the herdr server (pid {}): it holds other workspaces; `{} server stop` \
                 ends it",
                server.pid,
                herdr_command(&session)
            )));
        }
    } else {
        made.server = None;
    }
    // What is left of the fleet's own on tmux: a window it opened that the record does not have,
    // as that of a coordinator an older `setup` started.
    if let Some(mux) = mux.as_ref().filter(|_| kind == MuxKind::Tmux && closed)
        && let Ok(left) = herdr_call(mux, "server.fleet_windows", json!({})).await
    {
        for w in left["windows"].as_array().into_iter().flatten() {
            let (Some(window), Some(socket)) = (w["window"].as_str(), w["socket"].as_str()) else {
                continue;
            };
            say(note(format!(
                "left a window that the fleet opened: `tmux -S {} kill-window -t {window}` \
                 closes it",
                sh_quote(socket)
            )));
        }
    }
    // The fleet keeps its tmux server open when empty, so that a live host never sees pane ids
    // start again. With the host and the hub proved ended, the server that had setup's panes may
    // end with its last window, at once if it has none. Never on a services' machine: there the
    // unit's stop ends the server.
    let ended = !panes
        .iter()
        .filter(|p| p.role != Role::Coordinator)
        .any(|p| kept.contains(&p.role) || p.program.is_some_and(Proven::alive));
    if let Some(mux) = mux.as_ref().filter(|_| kind == MuxKind::Tmux && ended)
        && let Some(server) = made.tmux
        // A server the unit's stop ends is left to it; any other one is not ended by that.
        && !units::stop_ends(&ctx.paths.dir, &ctx.cli.instance, server.pid)?
        && tmux_server(mux).await == made.tmux
    {
        herdr_call(mux, "server.end_when_empty", json!({})).await?;
    }
    if kept.is_empty() {
        made.tmux = None;
    }
    made.save(&ctx.paths.dir)?;
    remove_services(&ctx)?;
    run::forget_shift(&ctx.paths.dir)?;
    board::forget(&ctx.paths.dir);
    take_skill_away(&ctx)?;
    stays()
}

#[cfg(test)]
mod tests {
    /// Setup picks no program that the start would refuse while another is there.
    #[test]
    fn setup_offers_the_programs_that_may_coordinate() {
        let kinds = |found: &[&'static str]| {
            let found: Vec<Found> = found
                .iter()
                .map(|kind| Found {
                    kind,
                    signed_in: None,
                })
                .collect();
            let kinds: Vec<&str> = may_coordinate(&found).iter().map(|a| a.kind).collect();
            kinds.join(" ")
        };
        assert_eq!(kinds(&["agy", "codex", "devin", "omp"]), "codex omp");
        assert_eq!(kinds(&["devin", "claude"]), "claude");
        assert_eq!(kinds(&["agy", "devin"]), "agy devin");
    }

    #[test]
    fn a_yes_is_taken_out_of_a_command_and_every_other_choice_stays() {
        let mut args: Vec<String> = [
            "agent-fleet",
            "setup",
            "--agreed",
            "work-without-asking",
            "--agreed",
            "services",
            "--agreed=work-without-asking",
            "--program",
            "claude",
        ]
        .map(String::from)
        .into();
        drop_yes(&mut args, Agreed::WorkWithoutAsking);
        assert_eq!(
            args.join(" "),
            "agent-fleet setup --agreed services --program claude"
        );
    }

    /// Longer than the 5 s from the first report of a host that starts to its full one.
    #[test]
    fn setup_looks_ten_seconds_for_a_report_before_it_says_that_it_waits() {
        use super::{REPORT_WAIT, report_look};
        assert_eq!(report_look().as_secs(), 10);
        assert_eq!(REPORT_WAIT.as_secs(), 100, "the look included");
    }

    /// #2957: plain `agent-fleet setup` asks for the repository first, and still waits.
    #[test]
    fn a_question_before_the_cleanup_lines_is_no_chance_to_stop_and_one_after_them_is() {
        let due = || {
            Pause {
                person: true,
                asked: ASKED.load(Relaxed),
                agreed: false,
                host: false,
                again: false,
            }
            .due()
        };
        ASKED.store(true, Relaxed);
        say_cleans();
        assert!(due(), "asked before the lines alone");
        ASKED.store(true, Relaxed);
        assert!(!due(), "asked after them");
    }

    /// #2957: no script, test or agent is held up, and nobody is asked twice.
    #[test]
    fn setup_waits_for_enter_only_where_a_person_had_no_chance_to_stop() {
        let first = || Pause {
            person: true,
            asked: false,
            agreed: false,
            host: false,
            again: false,
        };
        assert!(first().due());
        for (why, pause) in [
            (
                "no terminal",
                Pause {
                    person: false,
                    ..first()
                },
            ),
            (
                "asked",
                Pause {
                    asked: true,
                    ..first()
                },
            ),
            (
                "--agreed",
                Pause {
                    agreed: true,
                    ..first()
                },
            ),
            (
                "a host runs",
                Pause {
                    host: true,
                    ..first()
                },
            ),
            (
                "a second run",
                Pause {
                    again: true,
                    ..first()
                },
            ),
        ] {
            assert!(!pause.due(), "{why}");
        }
    }

    #[test]
    fn a_choice_made_at_the_question_is_in_the_command_to_run_again_once() {
        let of = |args: &[&str], chosen| {
            let mut args: Vec<String> = args.iter().map(|a| a.to_string()).collect();
            with_merges(&mut args, chosen);
            args.join(" ")
        };
        assert_eq!(of(&["setup"], Some("leads")), "setup --merges leads");
        assert_eq!(of(&["setup"], None), "setup");
        for typed in [
            &["setup", "--merges", "leads"][..],
            &["setup", "--merges=leads"],
        ] {
            assert_eq!(of(typed, Some("leads")), typed.join(" "));
        }
    }

    /// A choice of `setup` that the next command would lose is one the person's agent does not
    /// know it made (#2227).
    #[test]
    fn the_next_command_keeps_every_choice_setup_takes() {
        // These are other commands: none of them comes to the stop.
        const LEFT_OUT: [&str; 6] = ["guide", "check", "remove", "chat-skill", "help", "version"];
        let cli = crate::cli::Cli::command();
        let setup = cli.find_subcommand("setup").expect("setup");
        let all = cli.get_arguments().chain(setup.get_arguments());
        let choice = Choice {
            program: "claude",
            named: None,
            repo: Some(("o/r".into(), PathBuf::from("/nowhere/repo"))),
            no_forge: false,
            server: None,
            open: None,
        };
        let mut seen = 0;
        for arg in all {
            let Some(long) = arg.get_long().filter(|l| !LEFT_OUT.contains(l)) else {
                continue;
            };
            let mut typed = vec!["setup".to_string(), format!("--{long}")];
            if arg.get_action().takes_values() {
                typed.push("/nowhere/value".into());
            }
            let said = next_command(&typed, DEFAULT_INSTANCE, &choice);
            assert!(
                said.contains(&typed[1..].join(" ")),
                "--{long} is lost: {said}"
            );
            seen += 1;
        }
        assert!(seen > 10, "{seen}");
    }

    #[test]
    fn the_next_command_adds_what_was_found_once() {
        let choice = Choice {
            program: "claude",
            named: None,
            repo: Some(("o/r".into(), PathBuf::from("/nowhere/repo"))),
            no_forge: false,
            server: None,
            open: None,
        };
        let typed: Vec<String> = ["setup", "--agreed", "work-without-asking", "--repo=o/r"]
            .map(String::from)
            .into();
        let said = next_command(&typed, "tea", &choice);
        assert!(
            said.ends_with(
                "--instance tea setup --agreed work-without-asking '--repo=o/r' --checkout \
                 /nowhere/repo --program claude"
            ),
            "{said}"
        );
    }

    /// The stop for a missing address, and the command beside it as its reader completes it.
    #[test]
    fn the_next_command_with_the_address_added_is_one_setup_takes() {
        let choice = Choice {
            program: "claude",
            named: None,
            repo: Some(("o/r".into(), PathBuf::from("/nowhere/repo"))),
            no_forge: false,
            server: None,
            open: Some(elsewhere::Open {
                kind: Some("gitlab".into()),
                offered: None,
            }),
        };
        let typed: Vec<String> = ["setup", "--forge", "gitlab", "--required-job", "check"]
            .map(String::from)
            .into();
        let command = next_command(&typed, DEFAULT_INSTANCE, &choice);
        let said = choice.open.as_ref().map(elsewhere::Open::said).unwrap();
        let add = said.split_once("add: ").expect("what to add").1;
        let add = add.replace("<address>", "https://git.example.com/team/app");
        let whole = format!("{command} {add}");
        let words: Vec<String> = whole.split_whitespace().map(str::to_string).collect();
        // The whole command line's parser needs more stack than a test's thread has.
        let parse = std::thread::Builder::new()
            .stack_size(8 << 20)
            .spawn(move || <crate::cli::Cli as clap::Parser>::try_parse_from(words).map(drop));
        let parsed = parse.expect("a thread").join().expect("the parser");
        assert!(parsed.is_ok(), "{whole}: {:?}", parsed.err());
    }

    use super::*;

    #[test]
    fn a_removal_of_a_homebrew_install_ends_with_how_the_program_goes() {
        let last = |brew| kept(Path::new("/s"), Path::new("/d"), brew);
        assert!(
            last(true).ends_with(
                "\nTo take the program off this computer too: brew uninstall agent-fleet"
            )
        );
        assert!(last(false).ends_with("and every worktree."));
    }

    /// #1901: a hub that fails each request once, and a copy that has the coordinator's end.
    async fn failing_once(dir: &Path) -> (Ctx, Down) {
        use axum::response::IntoResponse;
        let down = Known::AgentDown(crate::event::AgentDown {
            agent: "agent:h/fleet/coordinator".into(),
            reason: None,
            session: None,
        });
        let host = crate::event::Actor {
            kind: crate::event::ActorKind::Host,
            id: "host:h".into(),
        };
        let event = crate::event::Envelope::new(host, "p", down).into_event();
        let ctx = asking(dir, "http://127.0.0.1:1");
        let copy = Store::open(&ctx.paths.replica()).unwrap();
        copy.append(&event).unwrap();
        let failed = std::sync::Arc::new(std::sync::Mutex::new(std::collections::BTreeSet::new()));
        let app = axum::Router::new().fallback(move |uri: axum::http::Uri| async move {
            if failed.lock().unwrap().insert(uri.path().to_string()) {
                let no = axum::Json(json!({"error": "busy"}));
                return (axum::http::StatusCode::INTERNAL_SERVER_ERROR, no).into_response();
            }
            match uri.path() {
                "/state" => axum::Json(State::default()).into_response(),
                _ if uri.query().unwrap_or_default().contains("after=") => {
                    axum::Json(json!([])).into_response()
                }
                _ => axum::Json(json!([event])).into_response(),
            }
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let hub = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        (asking(dir, &hub), to_come())
    }

    fn asking(dir: &Path, hub: &str) -> Ctx {
        std::fs::write(dir.join("token"), "tok").unwrap();
        let args = ["agent-fleet", "--hub", hub, "--instance", "two", "ps"].map(String::from);
        // Reading the arguments takes more stack in a debug build than a test's thread has.
        let read = std::thread::Builder::new()
            .stack_size(8 << 20)
            .spawn(|| clap::Parser::try_parse_from(args).unwrap());
        Ctx {
            cli: read.unwrap().join().unwrap(),
            paths: crate::client::Paths { dir: dir.into() },
        }
    }

    /// So long that a wait which does not end by itself is seen.
    fn to_come() -> Down {
        Down {
            agent: "agent:h/fleet/coordinator".into(),
            after: None,
            left: Duration::from_secs(3600),
        }
    }

    #[tokio::test]
    async fn a_request_that_fails_does_not_end_the_wait_for_the_coordinators_end() {
        let dir = tempfile::tempdir().unwrap();
        let (ctx, down) = failing_once(dir.path()).await;
        let end = until_said_down(&ctx, &down, || true).await;
        assert_eq!(end, SaidDown::Said);
        assert_eq!(end.line(&ctx), None);
    }

    #[tokio::test]
    async fn the_wait_ends_at_once_when_the_host_has_ended() {
        let dir = tempfile::tempdir().unwrap();
        // The hub listens and never answers with a state: only the host's end can end the wait.
        let app = axum::Router::new();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let ctx = asking(
            dir.path(),
            &format!("http://{}", listener.local_addr().unwrap()),
        );
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let end = until_said_down(&ctx, &to_come(), || false).await;
        assert_eq!(end, SaidDown::NobodyLeft);
        assert_eq!(
            end.line(&ctx).unwrap(),
            "the coordinator is closed, but the host did not confirm it: \
             `agent-fleet --instance two ps` may still list it"
        );
        let late = SaidDown::TimeUp.line(&ctx).unwrap();
        assert!(late.contains("did not confirm it within 30 s: `"), "{late}");
    }

    #[tokio::test]
    async fn the_wait_ends_at_once_when_the_hub_has_ended() {
        let dir = tempfile::tempdir().unwrap();
        // Nothing listens on port 1.
        let ctx = asking(dir.path(), "http://127.0.0.1:1");
        let end = until_said_down(&ctx, &to_come(), || true).await;
        assert_eq!(end, SaidDown::NobodyLeft);
    }

    #[test]
    fn a_full_disk_is_said_and_one_with_room_is_not() {
        let fleet = FleetConfig::parse(&crate::setup::fleet_toml(&["claude"])).unwrap();
        let with = |free: u64| {
            let mut s = State::default();
            let host = serde_json::from_value(json!({"agents": 0, "disk_free": free,
                "disk_total": 100_000_000_000u64, "ts": Utc::now()}));
            s.hosts.insert("h".into(), host.unwrap());
            too_full_line(&fleet, &s, "h")
        };
        let line = with(9_000_000_000).unwrap();
        assert!(
            line.contains("9.0 GB of disk are free, 10.0 GB are needed"),
            "{line}"
        );
        assert!(line.contains("up to 2 hours"), "{line}");
        let close = with(9_960_000_000).unwrap();
        assert!(close.contains("9.9 GB of disk are free"), "{close}");
        assert_eq!(with(10_000_000_000), None);
    }

    #[test]
    fn a_refusal_prints_no_command_that_writes_in_an_agents_name() {
        let agent = |pane| InTheWay {
            id: "agent:h/s/s-one",
            host: "h",
            session: "work",
            pane,
            here: true,
        };
        let shut = |session: &str, pane: &str| {
            close_command(MuxKind::Herdr, "default", "work", session, pane)
        };
        let asked = how_to_end(&[agent(Some("w4:p1"))], true, "herdr", &shut).join("\n");
        assert!(
            asked.contains("End the agent s-one, then tell me."),
            "{asked}"
        );
        assert!(
            !asked.contains("retire") && !asked.contains("close"),
            "{asked}"
        );
        let alone = how_to_end(&[agent(Some("w4:p1"))], false, "herdr", &shut).join("\n");
        assert!(
            alone.contains("s-one:\n    herdr --session work pane close w4:p1"),
            "{alone}"
        );
        assert!(!alone.contains('#'), "{alone}");
        // The same pane name in another session is another pane.
        let elsewhere = InTheWay {
            session: "mine",
            ..agent(Some("w4:p1"))
        };
        let both = [agent(Some("w4:p1")), elsewhere];
        let said = how_to_end(&both, false, "herdr", &shut).join("\n");
        assert_eq!(said.matches("pane close w4:p1").count(), 1, "{said}");
        assert!(said.contains("it runs in the session `mine`"), "{said}");
        // Nor is a tmux or a chat pane one of herdr's.
        for pane in ["%3", "term_1", "t3seat"] {
            assert_eq!(shut("work", pane), None, "{pane}");
        }
        let tmux = close_command(MuxKind::Tmux, "default", "s", "s", "%3").unwrap();
        assert!(tmux.contains(" kill-pane -t "), "{tmux}");
        assert!(alone.contains("ends that agent"), "{alone}");
    }

    #[test]
    fn each_workspace_of_the_same_repository_gets_its_own_close() {
        let tree = |id: &str, repo: &str| {
            json!({"workspace_id": id, "label": id,
                "worktree": {"repo_key": repo, "checkout_path": format!("/t/{id}")}})
        };
        let odd = json!({"workspace_id": "w4", "label": "x\u{1b}[2J",
            "worktree": {"repo_key": "a", "checkout_path": "/t/w4\nforged"}});
        let list = json!({"workspaces": [tree("w3", "a"), odd, tree("w5", "b"),
            {"workspace_id": "w6", "label": "none"}]});
        let lines = grouped_under(&list, "w3", "herdr", "coordinator");
        assert_eq!(lines[2], "    herdr workspace close w4");
        assert_eq!(lines.len(), 4, "{lines:?}");
        let all = lines.join("|");
        assert!(
            !all.contains('#') && !all.contains('\u{1b}') && !all.contains('\n'),
            "{all}"
        );
        for none in [Value::Null, json!({"workspaces": [tree("w3", "a")]})] {
            let lines = grouped_under(&none, "w3", "herdr", "coordinator");
            assert_eq!(lines.len(), 1);
            assert!(lines[0].contains("Look in herdr (`herdr`)"), "{lines:?}");
        }
    }

    /// A window's name and an asker's id come from other programs: neither may draw over the
    /// question that follows.
    #[test]
    fn which_coordinator_shows_what_would_draw_on_the_terminal() {
        use crate::event::{Actor, ActorKind, Envelope, Known};
        let id = "agent:h/s/coordinator";
        let by = "agent:h/s/x\u{1b}[2J";
        let mut state = State::default();
        for (kind, data) in [
            (
                "agent.up",
                json!({"agent": id, "host": "h", "state": "idle", "pane": "%1"}),
            ),
            (
                "spawn.requested",
                json!({"name": "coordinator", "agent": id, "host": "h", "session": "s",
                    "repo": "o/r", "branch": "b", "profile": "p", "brief": "x", "why": "w"}),
            ),
        ] {
            let body: Known = serde_json::from_value(json!({"type": kind, "data": data})).unwrap();
            let actor = Actor {
                kind: ActorKind::Agent,
                id: by.into(),
            };
            state.apply(&Envelope::new(actor, "p", body).into_event());
        }
        let pane = MadePane {
            role: Role::Coordinator,
            pane: "%1".into(),
            workspace: "@1".into(),
            shell: None,
            program: None,
            typed: false,
        };
        let label = Some("co\u{1b}[1A\nClose nothing".to_string());
        let said = which(
            Some(&state),
            &Made::default(),
            &pane,
            id,
            "window",
            label,
            "tmux",
        );
        assert!(!said.contains('\u{1b}'), "{said:?}");
        assert!(
            said.contains("window `co⟨U+001B⟩[1A⟨U+000A⟩Close nothing`"),
            "{said}"
        );
        assert!(
            said.contains("agent:h/s/x⟨U+001B⟩[2J asked for it"),
            "{said}"
        );
    }

    #[test]
    fn gone_only_on_proof() {
        use Seen::*;
        // (the recorded program runs, what the pane says, gone)
        for (alive, seen, gone) in [
            (false, Some(NoServer), true),
            (false, Some(Missing), true),
            (false, Some(ShellOnly), true),
            // After a rotation the recorded program has always ended.
            (false, Some(Busy), false),
            (false, Some(NoAnswer), false),
            // No pane of a multiplexer, with or without a herdr server.
            (false, None, false),
            (true, Some(NoServer), false),
            (true, Some(Missing), false),
            (true, Some(ShellOnly), false),
            (true, Some(Busy), false),
            (true, Some(NoAnswer), false),
            (true, None, false),
        ] {
            assert_eq!(proven_gone(alive, seen), gone, "{alive} {seen:?}");
        }
        // A T3 Code chat, the coordinator's seat or a taken one, counts as no pane.
        assert_eq!(mux_pane(Some(mux::SEAT_PANE)), None);
        assert_eq!(mux_pane(Some("t3chat-one")), None);
        assert_eq!(mux_pane(None), None);
        assert_eq!(mux_pane(Some("w:1")), Some("w:1"));
    }

    #[test]
    fn a_pane_runs_nothing_when_only_a_shell_is_left() {
        let me = Proven::of(std::process::id()).unwrap();
        let bare = || Now {
            shell: Some(me),
            ..Now::default()
        };
        assert!(nothing_runs(&bare(), Some("claude")), "only a shell");
        let busy = Now {
            under: vec![me],
            ..bare()
        };
        assert!(!nothing_runs(&busy, Some("claude")));
        // A pane with no shell between: its first process is the agent.
        let argv = crate::platform::argv(me.pid);
        let name = Path::new(&argv[0]).file_name().unwrap().to_str().unwrap();
        assert!(!nothing_runs(&bare(), Some(name)));
    }

    #[test]
    fn a_coordinator_another_asked_for_is_waited_for_and_never_taken_for_ours() {
        use crate::event::{
            Actor, ActorKind, Envelope, Known, SpawnRequested, SpawnResult, SpawnStarted,
        };
        let (id, me) = ("agent:h/s/coordinator", "agent:h/s/me");
        let now = Utc::now();
        let ago = |secs| now - chrono::Duration::seconds(secs);
        let event = |by: &str, at, body| {
            let kind = ActorKind::Agent;
            let mut e = Envelope::new(
                Actor {
                    kind,
                    id: by.into(),
                },
                "p",
                body,
            );
            e.ts = at;
            e
        };
        let request = |by: &str, at| {
            let asked: SpawnRequested = serde_json::from_value(json!({
                "name": "coordinator", "agent": id, "host": "h", "session": "s", "repo": "o/r",
                "branch": "b", "profile": "p", "brief": "x", "why": "t"
            }))
            .unwrap();
            event(by, at, Known::SpawnRequested(Box::new(asked)))
        };
        let theirs = request("agent:h/s/somebody", ago(20));
        let answer = Known::SpawnResult(SpawnResult {
            agent: id.into(),
            ok: true,
            pane: None,
            worktree: None,
            error: None,
            branch: None,
        });
        let mut answer = event("host:h", ago(10), answer).re(&theirs.id);
        answer.actor.kind = ActorKind::Host;
        // One of ours beside it, which no host will answer once the agent is up.
        let mine = request(me, ago(5));
        let fold = |events: &[&Envelope<Known>]| {
            let events: Vec<_> = events.iter().map(|e| (*e).clone().into_event()).collect();
            State::fold(&events)
        };

        // Not answered yet, then answered and not reported: under way both times.
        for events in [vec![&theirs], vec![&theirs, &answer]] {
            let state = fold(&events);
            assert_eq!(starting(&state, id, now).as_ref(), Some(&theirs.id));
            assert!(!asked_by(&state, id, me));
            assert!(asked_by(&state, id, "agent:h/s/somebody"));
        }
        // A later request of ours that nobody answered does not make theirs ours.
        assert!(!asked_by(&fold(&[&theirs, &answer, &mine]), id, me));
        // A host runs one now: an older ok answer of the other requester says nothing about it.
        for (old, running) in [(me, "agent:h/s/somebody"), ("agent:h/s/somebody", me)] {
            let old = request(old, ago(600));
            let mut ok = answer.clone().re(&old.id);
            ok.ts = ago(590);
            let run = request(running, ago(20));
            let started = Known::SpawnStarted(SpawnStarted {
                agent: id.into(),
                run: "r".into(),
            });
            let mut started = event("host:h", ago(15), started).re(&run.id);
            started.actor.kind = ActorKind::Host;
            let state = fold(&[&old, &ok, &run, &started]);
            assert!(asked_by(&state, id, running), "{running}");
        }
        // Long after its answer and still not reported: nothing is on its way.
        let late = now + crate::state::HOST_DOWN_AFTER;
        assert_eq!(starting(&fold(&[&theirs, &answer]), id, late), None);
    }

    #[test]
    fn the_units_get_what_finds_the_server_and_the_unit_files() {
        let got = finds(Some("/srv/tmux".into()), Some("/srv/config".into()));
        let pair = |k: &str, v: &str| (k.to_string(), v.to_string());
        let both = [
            pair("TMUX_TMPDIR", "/srv/tmux"),
            pair("XDG_CONFIG_HOME", "/srv/config"),
        ];
        assert_eq!(got, both);
        assert!(finds(None, Some("relative".into())).is_empty());
    }

    #[test]
    fn the_session_fleet_toml_names_is_used_on_herdr_too() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("fleet.toml"), "session = \"y\"\n").unwrap();
        for kind in [MuxKind::Herdr, MuxKind::Tmux] {
            let (answers, made) = (Answers::default(), Made::default());
            let got = session_of(dir.path(), &answers, &made, None, kind, "tea");
            assert_eq!(got, "y", "{kind:?}");
        }
    }

    #[test]
    fn the_coordinator_gets_the_strongest_profile_not_the_first_by_name() {
        let src = "brief = \"b.md\"\n\
                   [profiles.haiku]\nkind = \"claude\"\nargs = [\"--model\", \"haiku\"]\n\
                   [profiles.mine]\nkind = \"claude\"\n\
                   [profiles.opus]\nkind = \"claude\"\nargs = [\"--model\", \"claude-opus-5\"]\n\
                   [profiles.sonnet]\nkind = \"claude\"\nargs = [\"--model\", \"sonnet\"]\n\
                   [[rules]]\nprofile = \"haiku\"\n";
        let mut fleet = FleetConfig::parse(src).unwrap();
        let pick = |f: &FleetConfig| strongest_profile(f, "claude", None);
        let wanted = strongest_profile(&fleet, "claude", Some("sonnet"));
        assert_eq!(wanted.as_deref(), Some("sonnet"));
        let args = |a: &[&str]| a.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(model_of(&args(&["-x", "--model=opus"])), Some("opus"));
        assert_eq!(model_of(&args(&["--model", "opus"])), Some("opus"));
        assert_eq!(model_of(&args(&["--model"])), None);
        assert_eq!(pick(&fleet).as_deref(), Some("opus"));
        fleet.profiles.remove("opus");
        assert_eq!(pick(&fleet).as_deref(), Some("sonnet"));
        // One that names no model comes after those that name a known one.
        fleet.profiles.remove("sonnet");
        assert_eq!(pick(&fleet).as_deref(), Some("haiku"));
    }

    #[test]
    fn the_command_a_person_is_told_opens_the_session_setup_uses() {
        let herdr = Mux::herdr("/s");
        let open = |session| to_open(&herdr, session).0;
        assert_eq!(open("default"), "herdr");
        assert_eq!(open("walk"), "herdr --session walk");
        assert_eq!(open("a walk"), "herdr --session 'a walk'");
        let tmux = mux::for_host(MuxKind::Tmux, None, "i", "fleet", None).unwrap();
        assert_eq!(
            to_open(&tmux, "fleet"),
            (
                "tmux -L agent-fleet-i attach -t fleet".to_string(),
                "window"
            )
        );
    }

    #[test]
    fn only_a_clear_answer_says_that_the_server_is_down() {
        let down = br#"{"status":"not_running","running":false,"socket":"/s"}"#;
        assert_eq!(socket_of(down).unwrap(), None);
        let up = br#"{"running":true,"socket":"/s"}"#;
        assert_eq!(socket_of(up).unwrap(), Some("/s".into()));
        for unclear in [&b""[..], b"error: busy", b"{}", br#"{"running":true}"#] {
            assert!(socket_of(unclear).is_err());
        }
    }
}

#[cfg(test)]
mod seat_tests {
    use super::*;

    #[test]
    fn the_record_follows_a_moved_coordinator_and_no_other() {
        let pane = |pane: &str| MadePane {
            role: Role::Coordinator,
            pane: pane.into(),
            workspace: String::new(),
            shell: None,
            program: None,
            typed: false,
        };
        let at = |made: &Made| made.pane(Role::Coordinator).map(|p| p.pane.clone());
        let mut made = Made::default();
        assert!(!moved(&mut made, "w3", pane("w5")));
        assert_eq!(at(&made), None, "setup had started none");
        made.put(pane("w3"));
        assert!(!moved(&mut made, "w4", pane("w5")));
        assert_eq!(at(&made).as_deref(), Some("w3"), "a person's was moved");
        assert!(moved(&mut made, "w3", pane("w5")));
        assert_eq!(at(&made).as_deref(), Some("w5"));
    }

    #[test]
    fn setup_and_remove_ask_the_seat_first() {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path();
        assert!(!seat_holds_it(data).ok().unwrap());
        assert!(seat_lets_remove(data).is_ok());
        let place = crate::seat::Place {
            session: "s".into(),
            program: "claude".into(),
            url: "u".into(),
            token_file: "t".into(),
        };
        let at = |at| {
            let seat = Seat {
                version: 1,
                attempt: "one".into(),
                at,
            };
            crate::seat::write(data, &seat).unwrap();
        };
        at(SeatAt::Agreed(place.clone()));
        assert!(seat_holds_it(data).is_err());
        assert!(seat_lets_remove(data).is_err());
        at(SeatAt::Seated {
            place,
            thread: "th".into(),
        });
        assert!(seat_holds_it(data).ok().unwrap());
        let why = format!("{:#}", seat_lets_remove(data).unwrap_err());
        assert!(why.contains("move --to herdr"), "{why}");
        std::fs::write(crate::seat::path(data), "{").unwrap();
        assert!(seat_holds_it(data).is_err());
        assert!(seat_lets_remove(data).is_err());
    }
}
