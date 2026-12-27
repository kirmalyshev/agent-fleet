//! The multiplexer port. The host and the CLI speak herdr's RPC vocabulary (`agent.list`,
//! `pane.send_input`, `events.subscribe` …) to a `Mux`: herdr answers it over its socket, as it
//! always has; Orca (orca.dev) answers it in `mux/orca.rs`, by translating each method into
//! `orca … --json` calls and its answer into herdr's reply shape; tmux answers it in `mux/tmux.rs`.
//! A method with no equivalent fails with `unknown_method`, never a guess. Neither Orca nor tmux
//! pushes events on its CLI, so their subscriptions are one shared poller's diffs (`feed`), as
//! the same event lines herdr sends. This file holds the port, the pane model both CLI adapters
//! share, and the poller.

use std::collections::{BTreeMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use anyhow::{Context, Result, bail};
use serde_json::{Value, json};
use tokio::sync::watch;

mod herdr;
mod herdr_app;
#[cfg(test)]
pub(crate) use herdr_app::tests::{shell_core, typed};
mod joined;
mod orca;
mod t3code;
pub(crate) mod taken;
mod tmux;
pub(crate) mod view;

pub(crate) use herdr::{
    HERDR_PROTOCOL, NotTaken, herdr_call, herdr_subscribe, mux_gone, running_agent,
};
pub(crate) use herdr_app::{CoreFeed, HerdrApp};
pub(crate) use joined::{Away, Joined, SEAT_PANE, chat_at_work, find_t3, times_shown};
pub(crate) use orca::{ORCA_BIN, ORCA_TERMINAL_HOST, Orca};
#[cfg(test)]
pub(crate) use t3code::tests::{SIGNED_OUT, serve, signed_out};
pub(crate) use t3code::{
    Chat, Chats, FirstRun, Ledger as T3Ledger, RunFailures, Settings as T3Settings, T3Code,
};
pub(crate) use tmux::{Tmux, server_gone as tmux_server_gone};

/// What a thread with no screen says of a question to the person.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Question {
    Clear,
    Open,
    /// It cannot be read, or does not say: as good as open, and somebody must hear of it.
    Unread,
}

/// Which run of a multiplexer's server answers: equal before and after means it did not end and
/// come back in between. Compared, never read.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(crate) struct ServerId(String);

#[cfg(test)]
impl ServerId {
    /// A server that is not the one that answers.
    pub(crate) fn other() -> Self {
        ServerId("another server".into())
    }
}

/// Which multiplexer a host runs its agents in: machine fleet.toml
/// `mux = "herdr" | "orca" | "tmux" | "t3code"`.
#[derive(Clone, Debug)]
pub enum Mux {
    /// herdr, at its socket.
    Herdr(PathBuf),
    /// Orca, through its CLI.
    Orca(Arc<Orca>),
    /// tmux, through its CLI, on the fleet's own server.
    Tmux(Arc<Tmux>),
    /// T3 Code, through its MCP endpoint (`mux/t3code.rs`).
    T3Code(Arc<T3Code>),
    /// Herdr App's herdr-core, over its JSON-RPC socket (`mux/herdr_app.rs`).
    HerdrApp(Arc<HerdrApp>),
    /// One of the others, and the coordinator's chat beside it (`mux/joined.rs`).
    Joined(Arc<Joined>),
}

/// The same herdr socket, or the very same Orca or tmux.
impl PartialEq for Mux {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Mux::Herdr(a), Mux::Herdr(b)) => a == b,
            (Mux::Orca(a), Mux::Orca(b)) => Arc::ptr_eq(a, b),
            (Mux::Tmux(a), Mux::Tmux(b)) => Arc::ptr_eq(a, b),
            (Mux::T3Code(a), Mux::T3Code(b)) => Arc::ptr_eq(a, b),
            (Mux::HerdrApp(a), Mux::HerdrApp(b)) => Arc::ptr_eq(a, b),
            (Mux::Joined(a), Mux::Joined(b)) => Arc::ptr_eq(a, b),
            _ => false,
        }
    }
}

/// Why herdr refuses to start or name an agent `name`. The other multiplexers take any.
pub(crate) fn herdr_name_problem(name: &str) -> Option<String> {
    crate::state::name_problem(name)
}

/// Whether `pane` is the id of a chat: a seat or a taken one.
pub(crate) fn chat_pane(pane: &str) -> bool {
    pane == joined::SEAT_PANE || pane.starts_with(taken::PANE)
}

impl Mux {
    /// The multiplexer the agents run in: what every question about their panes is asked of.
    pub(crate) fn agents(&self) -> &Mux {
        match self {
            Mux::Joined(j) => &j.agents,
            other => other,
        }
    }

    /// Whether `pane` is a chat beside the terminal program's panes: the seated coordinator's
    /// or a taken one. A tell reaches it as a line, sent only while it is proved idle.
    pub(crate) fn is_chat(&self, pane: &str) -> bool {
        matches!(self, Mux::Joined(_)) && chat_pane(pane)
    }

    /// Whether `pane` is a terminal with processes to ask after; a chat is none, and asking
    /// it would read as a listing that failed.
    pub(crate) fn has_processes(&self, pane: &str) -> bool {
        !self.is_chat(pane)
    }

    /// The messages of the taken chat in `pane`, to see whether a line sent there arrived.
    pub(crate) async fn chat_messages(&self, pane: &str) -> Option<String> {
        match self {
            Mux::Joined(j) => j.chat_messages(pane).await,
            _ => None,
        }
    }

    /// Why this multiplexer would refuse to start or name an agent `name`: asked before
    /// anything is closed for a start (#2512).
    pub(crate) fn agent_name_problem(&self, name: &str) -> Option<String> {
        self.is_herdr().then(|| herdr_name_problem(name)).flatten()
    }

    pub(crate) fn is_herdr(&self) -> bool {
        matches!(self.agents(), Mux::Herdr(_))
    }

    /// `agent-fleet` as a line into a chat names it.
    pub(crate) fn chat_command(&self) -> String {
        match self {
            Mux::Joined(j) => j.command(),
            _ => "agent-fleet".into(),
        }
    }

    /// The `t3` program the coordinator's chat is written to with, by its full path.
    #[cfg(test)]
    pub(crate) fn give_t3(&self, program: PathBuf) {
        if let Mux::Joined(j) = self {
            j.give_t3(program);
        }
    }

    /// Whether the coordinator sits in a chat whose server has been silent for long: nobody
    /// hands out work until it is open again.
    pub(crate) fn coordinator_away(&self) -> Option<Away> {
        match self {
            Mux::Joined(j) => j.away(),
            _ => None,
        }
    }

    /// How long a seated chat's server is silent before `coordinator_away` says it.
    #[cfg(test)]
    pub(crate) fn set_away_after(&self, after: std::time::Duration) {
        if let Mux::Joined(j) = self {
            j.set_away_after(after);
        }
    }

    /// This port with the chats beside it, as a host of `session` has it: the coordinator's seat
    /// (`crate::seat`) and the taken chats (`mux/taken.rs`). Always built, and both files are
    /// read at each listing, so a chat needs no restart of the host. Without the files every
    /// answer is this port's own.
    pub(crate) fn with_seat(self, data_dir: &Path, session: &str, instance: &str) -> Mux {
        Mux::Joined(Arc::new(Joined::new(
            self,
            data_dir.to_path_buf(),
            session,
            instance,
        )))
    }

    /// The server that answers now; `Err` when that cannot be told. herdr's process at its
    /// socket, tmux's server process, Orca's runtime, T3 Code's MCP session, each of which ends
    /// with its server.
    pub(crate) async fn server(&self) -> Result<ServerId> {
        match self {
            Mux::Herdr(sock) => herdr::server(sock).await,
            Mux::Orca(o) => o.server().await,
            Mux::Tmux(t) => t.server().await,
            Mux::T3Code(t) => t.server().await,
            Mux::HerdrApp(a) => a.server().await,
            // The chat lives and dies on its own side (`lists`): a pane's server is the agents'.
            Mux::Joined(j) => return Box::pin(j.agents.server()).await,
        }
        .map(ServerId)
    }

    /// Whether the multiplexer lists `pane` now; `Err` when it does not say. No server is no
    /// list on tmux, so `false` alone proves no close: `server` must answer the same after it.
    pub(crate) async fn lists(&self, pane: &str) -> Result<bool> {
        match self {
            Mux::Herdr(_) => herdr::lists(self, pane).await,
            Mux::Orca(o) => Ok(o.panes().await?.contains_key(pane)),
            Mux::Tmux(t) => t.lists(pane).await,
            Mux::T3Code(t) => t.lists(pane).await,
            Mux::HerdrApp(a) => a.lists(pane).await,
            Mux::Joined(j) => j.lists(pane).await,
        }
    }

    /// Whether the backend implements `agent.rename`; the host reports it as `renames`. The match
    /// is exhaustive: a new backend must answer here, and implement the call, first (#759).
    pub fn renames(&self) -> bool {
        match self {
            Mux::Herdr(_) | Mux::Orca(_) | Mux::Tmux(_) | Mux::T3Code(_) | Mux::HerdrApp(_) => true,
            Mux::Joined(j) => j.agents.renames(),
        }
    }

    /// Why a failed `ping` means no agent can start, with what opens the multiplexer again.
    pub fn unreached(&self, session: &str) -> String {
        match self {
            Mux::Herdr(_) => format!(
                "the herdr session `{session}` is not running. Open it with `herdr --session {session}`."
            ),
            Mux::Orca(_) => "Orca is not ready. Open Orca on that machine.".into(),
            Mux::Tmux(_) => "tmux cannot be run on that machine.".into(),
            Mux::HerdrApp(_) => "herdr-core cannot be reached. Start it on that machine.".into(),
            Mux::T3Code(_) => "T3 Code cannot be reached. Start its server on that machine.".into(),
            Mux::Joined(j) => j.agents.unreached(session),
        }
    }

    /// [`Tmux::away`]: only tmux has a server that a unit starts.
    pub(crate) async fn server_away(&self) -> Option<(String, crate::service_unit::Away)> {
        match self.agents() {
            Mux::Tmux(t) => t.away().await,
            _ => None,
        }
    }

    /// The port of a scratch host (`crate::scratch_host`): its tmux server is its own, and the
    /// unit on this machine is the live fleet's, which it neither waits for nor starts.
    pub(crate) fn without_units(mut self) -> Mux {
        if let Mux::Tmux(t) = &mut self {
            // A scratch host left with the unit would start the live one: never silently.
            Arc::get_mut(t)
                .expect("a scratch host drops its unit before anything else holds its port")
                .leave_unit();
        }
        self
    }

    /// [`Tmux::start_skipped_unit`].
    pub(crate) async fn start_skipped_unit(&self) -> Option<String> {
        match self.agents() {
            Mux::Tmux(t) => t.start_skipped_unit().await,
            _ => None,
        }
    }

    /// Whether a pane is a terminal with a shell the host can type setup lines into (env exports,
    /// a readiness probe). T3 Code's is a thread: such a line would reach the agent as a prompt.
    pub fn has_shell(&self) -> bool {
        !matches!(self.agents(), Mux::T3Code(_))
    }

    /// Why no brief could ever be typed to a `kind` program here; `None` where one can.
    pub(crate) fn cannot_brief(&self, kind: &str) -> Option<String> {
        use crate::program::screen::{can_wait_empty, provable};
        if !matches!(self.agents(), Mux::HerdrApp(_)) || can_wait_empty(kind) {
            return None;
        }
        Some(format!(
            "{kind} cannot be told its brief in Herdr App, as the fleet cannot prove its prompt \
             empty; use herdr, or one of {} here",
            provable().collect::<Vec<_>>().join(", ")
        ))
    }

    /// The version a `kind` program must have to be briefed here; `None`: any.
    pub(crate) fn briefs_from(&self, kind: &str) -> Option<&'static str> {
        matches!(self.agents(), Mux::HerdrApp(_))
            .then(|| crate::program::screen::reports_from(kind))?
    }

    /// The taken chat (#2193) in `pane`.
    pub(crate) fn taken_chat(&self, pane: &str) -> Option<taken::Chat> {
        match self {
            Mux::Joined(j) => j.taken_chat(pane),
            _ => None,
        }
    }

    /// The taken chats of this host.
    pub(crate) fn taken_chats(&self) -> Vec<taken::Chat> {
        match self {
            Mux::Joined(j) => j.taken_chats(),
            _ => Vec::new(),
        }
    }

    /// Whether the chat in `pane` was given back.
    pub(crate) fn released(&self, pane: &str) -> bool {
        match self {
            Mux::Joined(j) => j.released(pane),
            _ => false,
        }
    }

    /// Whether a send into `pane` could answer a question it has open. A terminal's dialog is
    /// read from its screen instead.
    pub(crate) async fn question(&self, pane: &str) -> Question {
        match self {
            Mux::T3Code(t) => t.question(pane).await,
            Mux::Herdr(_) | Mux::Orca(_) | Mux::Tmux(_) | Mux::HerdrApp(_) => Question::Clear,
            Mux::Joined(j) => j.question(pane).await,
        }
    }

    /// What became of the run the brief started, on a multiplexer that runs the agent itself and
    /// so can fail it with no screen to show it; a terminal's screen is read instead.
    pub(crate) async fn first_run(&self, target: &str) -> Result<FirstRun> {
        match self {
            Mux::T3Code(t) => t.first_run(target).await,
            Mux::Herdr(_) | Mux::Orca(_) | Mux::Tmux(_) | Mux::HerdrApp(_) => Ok(FirstRun::Started),
            Mux::Joined(j) => Box::pin(j.agents.first_run(target)).await,
        }
    }

    /// Which of `panes` (the pane, whether its failure is on record) hold a failed run, where
    /// the multiplexer says so (T3 Code); nothing on every terminal.
    pub(crate) async fn run_failures(&self, panes: &[(String, bool)]) -> RunFailures {
        match self {
            Mux::T3Code(t) => t.run_failures(panes).await,
            Mux::Herdr(_) | Mux::Orca(_) | Mux::Tmux(_) | Mux::HerdrApp(_) => (Vec::new(), None),
            Mux::Joined(j) => Box::pin(j.agents.run_failures(panes)).await,
        }
    }

    /// Whether a `kind` agent's state here is nothing but the words of a file: tmux knows no
    /// states and reads them off the screen.
    pub(crate) fn state_from_a_file(&self, kind: Option<&str>) -> bool {
        matches!(self.agents(), Mux::Tmux(_)) && crate::program::screen::word_of_a_file(kind)
    }

    /// A tmux that no test runs a command on.
    #[cfg(test)]
    pub(crate) fn tmux_for_test() -> Self {
        Mux::Tmux(Arc::new(
            tmux::Tmux::new("test", "s").expect("a name tmux takes"),
        ))
    }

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

    /// Which multiplexer it is, as `[mux]` spells it.
    pub(crate) fn kind(&self) -> &'static str {
        match self {
            Mux::Herdr(_) => "herdr",
            Mux::Orca(_) => "orca",
            Mux::Tmux(_) => "tmux",
            Mux::T3Code(_) => "t3code",
            Mux::HerdrApp(_) => "herdr-app",
            Mux::Joined(j) => j.agents.kind(),
        }
    }

    /// For the host's start line: `herdr=<socket>`, as it always read, `orca=<cli>`, or
    /// `tmux=<server>/<session>`.
    pub fn describe(&self) -> String {
        match self {
            Mux::Herdr(s) => format!("herdr={}", s.display()),
            Mux::Orca(o) => format!("orca={}", o.bin.display()),
            Mux::Tmux(t) => format!("tmux={}", t.describe()),
            Mux::HerdrApp(a) => format!("herdr-app={}", a.describe()),
            Mux::T3Code(t) => format!("t3code={}", t.describe()),
            Mux::Joined(j) => j.describe(),
        }
    }

    /// The fleet instance a pane's `agent-fleet` must be told (`spawn::pane_identity`): a
    /// herdr pane's CLI finds it from its `HERDR_*` env; an Orca or tmux pane has none.
    pub fn told_instance(&self) -> Option<&str> {
        match self {
            Mux::Herdr(_) => None,
            Mux::Orca(o) => Some(&o.instance),
            Mux::Tmux(t) => Some(&t.instance),
            Mux::T3Code(t) => Some(&t.instance),
            Mux::HerdrApp(a) => Some(a.told_instance()),
            Mux::Joined(j) => j.agents.told_instance(),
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
            // Its agents are T3 Code's children and no pane's: no pid is known to be the fleet's.
            Mux::T3Code(_) => false,
            Mux::HerdrApp(a) => a.holds(procs, pid),
            Mux::Joined(j) => j.agents.holds(procs, pid),
        }
    }

    /// Whether a closed workspace took its panes with it: herdr's and tmux's (a window) do;
    /// Orca's `workspace.close` is a no-op (#700).
    pub fn workspace_close_closes_panes(&self) -> bool {
        !matches!(self.agents(), Mux::Orca(_) | Mux::T3Code(_))
    }

    /// Whether herdr's worktree dir is this host's orphan ground (#721): a herdr host's, and a
    /// tmux host's, which makes its trees there too (`Tmux::worktree_create_in`). Orca's agents
    /// never live there. Other instances' trees there are kept out by their instance log.
    pub fn reads_herdr_ground(&self) -> bool {
        match self {
            Mux::Herdr(_) | Mux::Tmux(_) => true,
            Mux::Orca(_) | Mux::T3Code(_) | Mux::HerdrApp(_) => false,
            Mux::Joined(j) => j.agents.reads_herdr_ground(),
        }
    }
}

/// The host's multiplexer: herdr needs its socket; Orca and tmux need none. tmux runs the
/// fleet `session` as a tmux session on the instance's own server (`Tmux::new`, in `mux/tmux.rs`).
pub fn for_host(
    kind: crate::fleet_config::MuxKind,
    herdr_socket: Option<PathBuf>,
    instance: &str,
    session: &str,
    t3code: Option<T3Settings>,
    app: Option<AppSettings>,
) -> Result<Mux> {
    match (kind, herdr_socket) {
        (crate::fleet_config::MuxKind::Orca, _) => Ok(Mux::orca(ORCA_BIN, instance)),
        (crate::fleet_config::MuxKind::T3Code, _) => match t3code {
            Some(s) => Ok(Mux::T3Code(Arc::new(T3Code::new(s, instance)?))),
            None => bail!(
                "mux = \"t3code\" needs a [t3code] section in the machine's fleet.toml: url, token_file, project"
            ),
        },
        (crate::fleet_config::MuxKind::Tmux, _) => {
            Ok(Mux::Tmux(Arc::new(Tmux::new(instance, session)?)))
        }
        (crate::fleet_config::MuxKind::HerdrApp, _) => match app {
            Some(a) => Ok(Mux::HerdrApp(Arc::new(HerdrApp::new(
                a.socket,
                instance,
                session,
                a.data_dir.join("herdr-app-worktrees.json"),
            )?))),
            None => bail!("mux = \"herdr-app\" needs core_socket in the machine's fleet.toml"),
        },
        (crate::fleet_config::MuxKind::Herdr, Some(s)) => Ok(Mux::herdr(s)),
        (crate::fleet_config::MuxKind::Herdr, None) => {
            bail!(
                "no herdr socket: pass --herdr-socket (or HERDR_SOCKET_PATH), or set mux = \"orca\", \"tmux\", \"t3code\" or \"herdr-app\" in the machine's fleet.toml"
            )
        }
    }
}

/// Where a machine's herdr-core is, and the host's data dir, which holds its worktree map.
pub struct AppSettings {
    pub(crate) socket: PathBuf,
    pub(crate) data_dir: PathBuf,
}

/// `core_socket` of the machine's `config_dir`, as the adapter takes it.
pub(crate) fn app_settings(config_dir: &Path, data_dir: &Path) -> Result<Option<AppSettings>> {
    Ok(
        crate::fleet_config::core_socket(config_dir)?.map(|socket| AppSettings {
            socket,
            data_dir: data_dir.to_path_buf(),
        }),
    )
}

/// Whether an agent in `pane` is a taken chat (#2193).
pub(crate) fn taken_pane(pane: &str) -> bool {
    pane.starts_with(taken::PANE)
}

/// The `[t3code]` section of the machine's `config_dir` as the adapter takes it; `data_dir`
/// holds its ledger of launched threads.
pub(crate) fn t3_settings(config_dir: &Path, data_dir: &Path) -> Result<Option<T3Settings>> {
    Ok(
        crate::fleet_config::t3code_config(config_dir)?.map(|c| T3Settings {
            url: c.url,
            token_file: c.token_file,
            project: c.project,
            data_dir: data_dir.to_path_buf(),
        }),
    )
}

/// A local Core terminal address (`t1`, then Core's own no-vowel alphabet), never a mirrored
/// `machine/t1` and never herdr's `%1`.
pub(crate) fn core_terminal_address(pane: &str) -> bool {
    pane.strip_prefix('t').is_some_and(|rest| {
        rest.starts_with(|c: char| matches!(c, '1'..='9'))
            && rest
                .bytes()
                .all(|b| b"0123456789bcdfghjkmnpqrstvwxyz".contains(&b))
    })
}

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

/// An error after Orca may have acted: no longer `NotTaken`, so no caller takes the request
/// for one that never happened and repeats it.
pub(crate) fn acted(e: anyhow::Error) -> anyhow::Error {
    anyhow::anyhow!("{e:#}")
}

/// One subscription's wish, from herdr's `events.subscribe` list.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Want {
    Detected,
    Closed,
    Status(String),
}

fn wants_of(subs: &Value) -> Vec<Want> {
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

/// The pane of the agent that is up under `name`, when it is proved to be the one of a request
/// made at `since`: the agent came up after it (`up` is its life id and the pane it reports),
/// the multiplexer shows one of that name, in that pane, and, for a tree the spawn was given,
/// inside that tree. Else what is missing (#2437). An older agent of the name proves nothing.
pub(crate) async fn proven_pane(
    mux: &Mux,
    name: &str,
    tree: Option<&str>,
    since: chrono::DateTime<chrono::Utc>,
    up: Option<(&str, Option<&str>)>,
) -> std::result::Result<String, &'static str> {
    let (life, reported) = up.ok_or("no agent of that name is up")?;
    let born = ulid::Ulid::from_string(life)
        .map(|id| chrono::DateTime::<chrono::Utc>::from(id.datetime()));
    if !born.is_ok_and(|at| at >= since) {
        return Err("the agent that is up did not come up after the request");
    }
    let got = herdr_call(mux, "agent.get", json!({ "target": name }))
        .await
        .map_err(|_| "the multiplexer shows no agent of that name")?;
    let agent = running_agent(&got)
        .filter(|a| a["name"].as_str().is_none_or(|n| n == name))
        .ok_or("the multiplexer shows no agent of that name")?;
    let pane = agent["pane_id"]
        .as_str()
        .ok_or("the multiplexer names no pane for it")?;
    if reported.is_some_and(|p| p != pane) {
        return Err("its pane is not the one the agent reports");
    }
    if let Some(tree) = tree {
        let tree = crate::scan::real(tree);
        let inside = ["foreground_cwd", "cwd"]
            .iter()
            .filter_map(|k| agent[*k].as_str())
            .any(|d| Path::new(&crate::scan::real(d)).starts_with(&tree));
        if !inside {
            return Err("its pane is not in the tree the spawn was given");
        }
    }
    Ok(pane.to_string())
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub(crate) use super::orca::tests::stub;

    #[test]
    fn only_herdr_app_refuses_a_program_it_could_never_brief() {
        let d = tempfile::tempdir().unwrap();
        let app = HerdrApp::new("/c.sock", "inst", "s", d.path().join("t.json")).unwrap();
        let app = Mux::HerdrApp(std::sync::Arc::new(app));
        for kind in ["claude", "codex", "devin", "agy"] {
            assert_eq!(app.cannot_brief(kind), None, "{kind}");
        }
        for kind in ["cursor", "grok", "omp", "opencode"] {
            let why = app.cannot_brief(kind).unwrap();
            assert!(
                why.contains("cannot be told its brief in Herdr App"),
                "{why}"
            );
        }
        assert_eq!(Mux::herdr("/s").cannot_brief("opencode"), None);
    }

    #[test]
    fn t3code_needs_its_section_has_no_shell_and_reads_no_herdr_ground() {
        use crate::fleet_config::MuxKind;
        let e = for_host(MuxKind::T3Code, None, "i", "s", None, None).unwrap_err();
        assert!(format!("{e:#}").contains("[t3code]"), "{e:#}");
        let d = tempfile::tempdir().unwrap();
        let m = for_host(
            MuxKind::T3Code,
            None,
            "inst",
            "s",
            Some(T3Settings {
                url: "http://127.0.0.1:1".into(),
                token_file: d.path().join("t"),
                project: "p".into(),
                data_dir: d.path().to_path_buf(),
            }),
            None,
        )
        .unwrap();
        assert!(!m.has_shell() && !m.reads_herdr_ground() && m.renames());
        assert_eq!(m.told_instance(), Some("inst"));
        assert!(Mux::herdr("/s").has_shell());
    }

    #[test]
    fn every_backend_reports_that_it_renames() {
        // The host says `renames` from this; a backend without `agent.rename` must say false (#759).
        assert!(Mux::herdr("/nonexistent.sock").renames());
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

    #[test]
    fn herdr_needs_its_socket_and_orca_none() {
        use crate::fleet_config::MuxKind;
        assert!(matches!(
            for_host(MuxKind::Orca, None, "i", "s", None, None).unwrap(),
            Mux::Orca(_)
        ));
        // A host started in a herdr pane has a socket in its env: Orca still wins.
        assert!(matches!(
            for_host(MuxKind::Orca, Some("/s".into()), "i", "s", None, None).unwrap(),
            Mux::Orca(_)
        ));
        assert_eq!(
            for_host(MuxKind::Herdr, Some("/s".into()), "i", "s", None, None).unwrap(),
            Mux::herdr("/s")
        );
        let e = for_host(MuxKind::Herdr, None, "i", "s", None, None).unwrap_err();
        assert!(format!("{e:#}").contains("mux = \"orca\""), "{e:#}");
    }

    #[test]
    fn tmux_needs_no_socket_is_told_its_instance_and_its_window_takes_its_panes() {
        use crate::fleet_config::MuxKind;
        let m = for_host(MuxKind::Tmux, Some("/s".into()), "inst", "sess", None, None).unwrap();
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
}

#[cfg(test)]
mod seat_tests {
    use super::*;

    /// #2227, #2193: the start line names what is joined, and without a file it is the
    /// multiplexer's own.
    #[test]
    fn the_start_line_names_the_chats_that_are_there() {
        let dir = tempfile::tempdir().unwrap();
        let port = Mux::herdr("/s").with_seat(dir.path(), "s", "i");
        assert!(port.is_herdr() && port.kind() == "herdr");
        assert_eq!(port.describe(), "herdr=/s");
        std::fs::write(crate::seat::path(dir.path()), "{").unwrap();
        assert_eq!(port.describe(), "herdr=/s and a coordinator's seat");
        std::fs::write(taken::path(dir.path()), "{").unwrap();
        assert_eq!(
            port.describe(),
            "herdr=/s and a coordinator's seat and taken chats"
        );
    }
}
