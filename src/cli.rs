//! The command line: the clap definitions of every command and subcommand, and the parsers of
//! their argument values.

pub(crate) mod assess;
pub(crate) mod chat;
pub(crate) mod coordinator;
pub(crate) mod coordinator_move;
mod coordinator_pane;
pub(crate) mod ctx;
pub(crate) mod due;
pub(crate) mod ended;
pub(crate) mod found;
pub(crate) mod gate;
pub(crate) mod goals;
pub(crate) mod handover;
pub(crate) mod kill;
pub(crate) mod leads;
pub(crate) mod merges;
pub(crate) mod onboard;
pub(crate) mod panes;
pub(crate) mod peek;
pub(crate) mod peers;
pub(crate) mod phones;
pub(crate) mod priority;
pub(crate) mod prs;
pub(crate) mod remote_board;
pub(crate) mod rules;
pub(crate) mod said;
pub(crate) mod spawns;
pub(crate) mod take_in;
pub(crate) mod tasks;
pub(crate) mod teardown;
pub(crate) mod tells;
pub(crate) mod writes;

use crate::*;

/// One event log for a fleet of coding agents: presence, tasks, blockers, asks and doorbells.
#[derive(Parser)]
#[command(version = env!("AGENT_FLEET_VERSION"), about)]
pub(crate) struct Cli {
    /// Which fleet: one instance per project or product, each with its own hub, log, token,
    /// spool, replica and fleet.toml [default: in a herdr pane, the instance named after its
    /// session when this computer has one (its fleet.toml or its hub file); else `default`].
    /// One other than `default` with no hub yet stops the command.
    #[arg(
        long,
        global = true,
        env = "AGENT_FLEET_INSTANCE",
        default_value = client::DEFAULT_INSTANCE,
        hide_default_value = true
    )]
    pub(crate) instance: String,
    /// Hub URL, or a comma-separated list of the same hub's URLs: the first that answers is used
    /// until it fails [default: the one this instance's hub wrote; for the default instance else
    /// http://127.0.0.1:7710].
    #[arg(long, global = true, env = "AGENT_FLEET_HUB")]
    pub(crate) hub: Option<String>,
    /// Bearer token file [default: <data dir>/token].
    #[arg(long, global = true, env = "AGENT_FLEET_TOKEN_FILE")]
    pub(crate) token_file: Option<PathBuf>,
    /// Who is writing: `agent:<host>/<session>/<name>`. Derived from herdr when run inside a pane.
    #[arg(long = "as", global = true, env = "AGENT_FLEET_AGENT")]
    pub(crate) me: Option<String>,
    /// Project for events that do not name one through a task id.
    #[arg(
        long,
        global = true,
        env = "AGENT_FLEET_PROJECT",
        default_value = "default"
    )]
    pub(crate) project: String,
    /// `--project` was typed: `default` and the variable are not the writer's word for one.
    #[arg(skip)]
    pub(crate) project_given: bool,
    /// The hub in use, kept between the command's clients.
    #[arg(skip)]
    pub(crate) hubs: client::KeptHubs,
    /// This machine's name in agent and host ids; `agent-fleet host` and the CLI must agree on it
    /// [default: the system hostname].
    #[arg(long, global = true, env = "AGENT_FLEET_HOST")]
    pub(crate) host_name: Option<String>,
    #[command(subcommand)]
    pub(crate) cmd: Cmd,
}

impl Cli {
    /// The global flags as given, for a command this one starts, but for `--as`: each caller
    /// says whose that command is. A new global flag is added here.
    pub(crate) fn passed_on(&self) -> Vec<String> {
        let mut v = vec![
            "--instance".into(),
            self.instance.clone(),
            "--project".into(),
            self.project.clone(),
        ];
        for (flag, val) in [
            ("--hub", self.hub.clone()),
            (
                "--token-file",
                self.token_file.as_ref().map(|p| p.display().to_string()),
            ),
            ("--host-name", self.host_name.clone()),
        ] {
            if let Some(val) = val {
                v.extend([flag.to_string(), val]);
            }
        }
        v
    }
}

#[derive(Subcommand)]
pub(crate) enum PeerCmd {
    /// Dial another hub: its operator runs `mint-token peer:<your name>` there and gives you the
    /// file. Needs this machine's hub to run; it dials by itself.
    Add {
        /// What this hub calls that one: `tell peer:<name>/<agent>`.
        name: String,
        /// The other hub's address, `http://…` or `https://…`.
        url: String,
        #[arg(long)]
        token_file: PathBuf,
        /// Tell the sender once when a question got no answer this long.
        #[arg(long, default_value_t = crate::peers::REMIND_HOURS)]
        remind_hours: u32,
    },
    /// Neither dial the hub nor take its dials any more.
    Rm { name: String },
    /// The hubs this one dials and the ones that may dial in, and whether each link is up.
    Ls,
}

#[derive(Subcommand)]
pub(crate) enum PanesCmd {
    /// Let them be read. It takes the file `mint-token panes:<this machine>` wrote on the hub's
    /// machine; the running host picks it up by itself.
    On { token_file: PathBuf },
    /// No longer. Open views end within a second.
    Off,
    /// Whether the board may type into them too. Off until turned on, after reading.
    Typing {
        #[command(subcommand)]
        cmd: TypingCmd,
    },
}

#[derive(Subcommand)]
pub(crate) enum TypingCmd {
    /// Let the board type into this machine's coordinator and leads. It says who can then type
    /// and asks for a `yes`, in a terminal of your own.
    On,
    /// No longer. Reading stays as it is.
    Off,
}

#[derive(Subcommand)]
pub(crate) enum Cmd {
    /// Run the hub: the log, the fold and the sequencer, over HTTP + SSE.
    Hub {
        /// Repeat to bind several addresses; clients on this host get the loopback one.
        #[arg(long, default_value = "127.0.0.1:7710")]
        listen: Vec<SocketAddr>,
        /// [default: <data dir>/hub.db]. Any other db leaves the instance's `hub` file alone.
        #[arg(long)]
        db: Option<PathBuf>,
        /// Read the log and fold it, read-only, and exit 0 when this binary can run it. A hub
        /// follows a replaced binary only after this passes. The folded state is saved beside the
        /// log (`hub.state.json`), so the start that follows is short.
        #[arg(long)]
        check: bool,
    },
    /// The links to other hubs, for tells between them. An operator's command: an agent is
    /// refused.
    Peer {
        #[command(subcommand)]
        cmd: PeerCmd,
    },
    /// Mint a token that may post only as `host:<name>` (and its agents) or `agent:<name>` (the
    /// agents on that host), into the hub's token table; or `panes:<name>`, which posts nothing
    /// and only lets that host show its panes; or `peer:<name>`, which only lets another hub
    /// dial this one to tell (`peer add` there). Run it where the hub runs.
    MintToken {
        /// `host:<name>`, `agent:<name>`, `panes:<name>` or `peer:<name>`.
        scope: String,
        /// A new file (mode 0600) to write the token to; copy it to that host.
        #[arg(long)]
        out: PathBuf,
    },
    /// Whether the board on the hub may show the panes of this machine's coordinator and leads,
    /// read only. Off until turned on; run it on the machine whose panes they are.
    Panes {
        #[command(subcommand)]
        cmd: PanesCmd,
    },
    /// Run the host agent for one herdr session: presence, machine load/memory/disk, replica,
    /// doorbell delivery, and spawn requests for this host.
    Host {
        /// herdr's socket. Required unless the machine's fleet.toml sets `mux = "orca"` or `"tmux"`.
        #[arg(long, env = "HERDR_SOCKET_PATH")]
        herdr_socket: Option<PathBuf>,
        /// The session's name. In a herdr pane it may be left out.
        #[arg(long, env = "HERDR_SESSION")]
        session: Option<String>,
        /// A repository whose worktrees to watch even when no agent works in it, as
        /// `<owner/repo>=<checkout>` also the checkout a `spawn.requested` runs against.
        /// Repeatable. Adds to the repos connected with `agent-fleet repo add` (re-read at each
        /// spawn and scan); a flag wins over the config for the same repo.
        #[arg(long = "repo", value_parser = parse_repo)]
        repos: Vec<(Option<String>, PathBuf)>,
        /// A lock directory to report as a resource, `<name>=<dir>`. Repeatable.
        #[arg(long = "lock", value_parser = parse_lock)]
        locks: Vec<(String, PathBuf)>,
        /// Minutes an agent may idle or block after working before its lead is told STALLED.
        #[arg(long = "stall-min", default_value_t = spawn::STALL_MIN)]
        stall_min: u64,
        /// Minutes an idle agent's BLOCKED/QUESTION may go unanswered before its lead is re-rung.
        #[arg(long = "waiting-min", default_value_t = crate::state::WAITING_MIN)]
        waiting_min: u64,
        /// Act on a stuck agent — Enter/Escape/continue keystrokes and handoffs. Off, the
        /// host only classifies, records `agent.stuck`, and tells the lead.
        #[arg(long)]
        stuck_act: bool,
        /// Start nothing: read this host's log and save the state beside it, so that the next
        /// start of this very program is short. An update runs it while the old host still serves.
        #[arg(long)]
        check: bool,
    },
    /// Linux, run as root once per host: keep the host's token where its agents cannot read
    /// it (#547). Needs `--token-file` (the host's own minted `host:<name>` token) and `--hub`
    /// (the hub's address, pinned in the unit). Copies the token to a root-owned 0600 file and
    /// this binary to a root-owned path, writes a system unit that runs the host as `--user`;
    /// starts nothing. The arguments after `--` are `agent-fleet host`'s.
    HostInstall {
        #[arg(long)]
        user: String,
        #[arg(last = true)]
        host_args: Vec<String>,
    },
    /// What the unit `host-install` writes runs as root: seals the root-owned token in a new
    /// session keyring, drops to `--user`, and execs `agent-fleet <args>`.
    #[command(hide = true)]
    HostLaunch {
        #[arg(long)]
        user: Option<String>,
        #[arg(long, default_value = crate::hostseal::SEALED)]
        sealed: PathBuf,
        /// The user's `agent-fleet`, exec'd after the privilege drop.
        #[arg(long)]
        exe: PathBuf,
        #[arg(last = true)]
        args: Vec<String>,
    },
    /// What a host starts to run one merge gate apart from itself (#1412).
    #[command(hide = true)]
    JobRun { dir: PathBuf },
    /// Report a release gate run to the hub: `started` (prints `gate.started <run>`), one `lane`
    /// per lane, `finished` with the verdict, so a release is a state the board shows. A red
    /// `finished` also opens one unowned root-cause task for the run, which the fleet ends once
    /// the same gate is green at that commit or a newer one, unless an agent has taken it.
    Gate {
        #[command(subcommand)]
        cmd: GateCmd,
    },
    /// Protocol metadata.
    Api {
        #[command(subcommand)]
        cmd: ApiCmd,
    },
    /// What every agent is doing.
    Ps,
    /// The agents that run already and the fleet does not know: T3 Code's chats and the programs
    /// the hosts' scan sees. It only reads, and prints no text of a chat.
    Found {
        #[arg(long)]
        json: bool,
        #[command(flatten)]
        change: FoundChange,
    },
    /// What each agent's process tree holds on this machine, by kind: the agent CLI, MCP servers by name, browsers, dev servers, tests, builds; processes no agent owns come last.
    Top,
    /// Print what is on an agent's screen, without opening its window. It only reads, and for
    /// an agent of this machine only.
    Peek {
        /// The agent's short name or full id.
        agent: String,
    },
    /// How many more agents each host has room for, heavy and light, from its last health
    /// report and what its agents held in the last day; the line names what gave none. It
    /// changes nothing.
    Room,
    /// Every host that is up pulls `main` in the clone its binary was built from, rebuilds and
    /// restarts when the pulled commits change the binary, and prints the commit each one then
    /// runs. A dirty clone or one not on `main` refuses. A host with a merge under way is
    /// skipped, and named.
    SelfUpdate {
        /// Only this host.
        #[arg(long)]
        host: Option<String>,
    },
    /// The rules of this fleet's agents: which copies in the settings folder were edited.
    /// `--show` prints the finished text a role starts with. Only `--take` and `--undo` change
    /// anything, for a person or the coordinator.
    Rules {
        /// The role whose text to print.
        #[arg(long, value_enum)]
        show: Option<RoleName>,
        /// The program's own text of today, not your edited copy.
        #[arg(long, requires = "show")]
        new: bool,
        /// With the addition of this repository (`owner/repo`), from its default branch.
        #[arg(long, requires = "show")]
        repo: Option<String>,
        /// Take the program's texts: your own parts move to `rules.md`, the old files are kept.
        #[arg(long, conflicts_with = "show")]
        take: bool,
        /// Leave out for good the parts of the program's text that your copy does not have.
        #[arg(long, requires = "take")]
        leave_out: bool,
        /// Bring back the files the newest `--take` replaced.
        #[arg(long, conflicts_with_all = ["show", "take"])]
        undo: bool,
        /// Undo every `--take`, not only the newest: before you return to an older version.
        #[arg(long, requires = "undo")]
        all: bool,
    },
    /// What the next release would be: the newest commit of `origin/main` whose checks all
    /// passed, its number and its notes. Run in a whole clone; `gh` answers for the checks. It
    /// changes nothing.
    Release {
        /// Print the plan. The only thing this command does yet.
        #[arg(long, required = true)]
        plan: bool,
        /// Release this commit of `main` (40 hex characters): every check of it, the Mac's too,
        /// must have passed, else the command fails and says what is missing.
        #[arg(long)]
        commit: Option<String>,
        /// Write the release notes to this file.
        #[arg(long)]
        notes: Option<std::path::PathBuf>,
    },
    /// Every host that is up (or only `--host`) runs its disk sweep now, with the same proofs as
    /// its own, past its timers and pressure triggers (stale target caches go even with room;
    /// Docker prune and repo cleans keep their gates), and prints its report: the space freed
    /// on each filesystem, what it removed, and what it kept and why.
    Sweep {
        /// Only this host.
        #[arg(long)]
        host: Option<String>,
    },
    /// The agent-fleet instances on this machine and the hub each one uses.
    Instances,
    /// Write this machine's fleet.toml, brief.md, coordinator.md and rules.md (yours, for your own
    /// rules) into the instance's config dir (`AGENT_FLEET_CONFIG_DIR` overrides it): commented
    /// templates with a profile for each agent program on PATH and one default rule. Never
    /// overwrites an existing file. Lists the user-level Claude and Codex skills that drive
    /// terminals (herdr, tmux, cmux).
    Init,
    /// Before going back to an older release: what to do on this machine, in order. `--apply`
    /// takes the settings that release refuses out of fleet.toml; only a person may.
    PrepareDowngrade {
        /// Take those settings out; the file as it was is kept beside it.
        #[arg(long)]
        apply: bool,
    },
    /// From the installed program to a working board: writes the settings, starts the hub and
    /// the host in panes, connects a repository, starts the coordinator and opens the board.
    /// Does only what is not done yet, so run it again after a restart. Never installs or signs
    /// in. Without a terminal it asks nothing.
    Setup {
        /// Only print the steps for the agent that sets the fleet up for a person, as this
        /// version does it. Looks at nothing and changes nothing.
        #[arg(long, conflicts_with_all = ["check", "remove", "repo", "checkout", "program", "session", "port", "agreed", "service", "test", "again"])]
        guide: bool,
        /// Only look: each thing in one line. Changes nothing; exits 1 while something is to fix.
        #[arg(long, conflicts_with_all = ["remove", "repo", "checkout", "program", "port"])]
        check: bool,
        /// Take away what `setup` started: its panes, and the herdr server if it started that.
        /// Settings, log, token and worktrees stay. Refused while the fleet runs agents.
        #[arg(long, conflicts_with_all = ["repo", "checkout", "program", "port", "session"])]
        remove: bool,
        /// The repository to connect, `owner/repo` [default: the checkout you stand in].
        #[arg(long)]
        repo: Option<String>,
        /// Its checkout [default: the folder you stand in].
        #[arg(long)]
        checkout: Option<PathBuf>,
        /// The checkout's `origin` is on no forge: connect it with none, only git.
        #[arg(long)]
        no_forge: bool,
        /// The checkout's `origin` is not on GitHub: the server that holds it, or `none` for
        /// only git.
        #[arg(long, value_parser = ["gitlab", "onedev", "none"], conflicts_with_all = ["check", "remove", "no_forge", "chat_skill", "guide"])]
        forge: Option<String>,
        /// The project's address there, `https://<server>/<project path>`.
        #[arg(long, requires = "forge", conflicts_with_all = ["check", "remove", "no_forge", "chat_skill", "guide"])]
        url: Option<String>,
        /// A job there whose build must be green before the fleet lands a change; repeatable.
        /// With none, the fleet lands nothing there.
        #[arg(long = "required-job", requires = "forge", conflicts_with_all = ["check", "remove", "no_forge", "chat_skill", "guide"])]
        required_jobs: Vec<String>,
        /// The agent program that runs the coordinator.
        #[arg(long)]
        program: Option<String>,
        /// The herdr or tmux session [default: the one `setup` used before; else with herdr a
        /// named fleet's own name; else the one you are in, else `default`, or `fleet` with
        /// tmux].
        #[arg(long)]
        session: Option<String>,
        /// The hub's port on this machine, when the usual one (7710) is taken.
        #[arg(long)]
        port: Option<u16>,
        /// On trial, may change or go away: only give the person's own chats the skill `fleet`
        /// (Claude Code, Codex), or with `--remove` take only it away. Works on any fleet and
        /// touches nothing else.
        #[arg(long, conflicts_with_all = ["guide", "check", "repo", "checkout", "no_forge", "program", "session", "port", "agreed", "service", "test", "again"])]
        chat_skill: bool,
        /// What the person said yes to; repeatable. Recorded with the time and version. setup
        /// knows it only from whoever passes this: it cannot prove that a person said it.
        #[arg(long, value_enum, conflicts_with_all = ["check", "remove"])]
        agreed: Vec<onboard::Agreed>,
        /// Who says yes to merging a change that is ready: `ask` the person every time, `visible`
        /// asks about what a user sees, `leads` decide, or `never`: people merge. It counts for
        /// every repository of the fleet.
        #[arg(long, hide = !crate::writers::WRITERS_ON, conflicts_with_all = ["guide", "check", "remove", "chat_skill"])]
        merges: Option<String>,
        /// Make the hub, the host and, with tmux, its server services that start with the
        /// computer. Linux with systemd; needs `--agreed services` or a yes typed here. A fleet
        /// that `setup` started in panes is moved, its agents at work.
        #[arg(long, conflicts_with_all = ["check", "remove"])]
        service: bool,
        /// Move the hub and the host of a fleet with services back into panes. No agent is ended.
        #[arg(long, conflicts_with_all = ["check", "remove", "service", "guide", "chat_skill", "test"])]
        no_service: bool,
        /// Run the last test: one small task through the fleet, on your own subscription to the AI
        /// program. Needs `--agreed test-task`, now or in a run before.
        #[arg(long, conflicts_with_all = ["check", "remove"])]
        test: bool,
        /// With --test: test a fleet that passed before. It spends again.
        #[arg(long, requires = "test")]
        again: bool,
    },
    /// Print the coordinator prompt for this machine's hub: the generic coordinator agent
    /// (`coordinator.md` in the config dir, written by `init`), then your `rules.md`, then each
    /// connected repository with the project rules to read for it. With `claude`,
    /// `codex`, `omp` or `cursor`, start that program in this terminal with the prompt loaded; its
    /// first message has it take the root-coordinator role. Only `claude` and `codex` support `--pane`, only `claude` `rotate`. `tick` snapshots host pressure, quota, PRs
    /// and probes and wakes the coordinator only on change.
    #[command(args_conflicts_with_subcommands = true)]
    Coordinator {
        #[command(subcommand)]
        cmd: Option<CoordinatorCmd>,
        /// The agent program to start (`claude`, `codex`, `omp` or `cursor`). Omit to print the prompt.
        program: Option<String>,
        /// Start it in this herdr pane (at a shell prompt) instead of this terminal.
        #[arg(long, requires = "program")]
        pane: Option<String>,
    },
    /// Connect a repository to the fleet on this machine: `add` records its checkout in the
    /// machine's fleet.toml, `ls` lists, `rm` disconnects. The host picks changes up without a
    /// restart.
    Repo {
        #[command(subcommand)]
        cmd: RepoCmd,
    },
    /// Per-worktree dev environments from the repository's `.agent-fleet/dev.toml` (`up`, `down`,
    /// `status` …: each worktree gets a slot with its own ports and values, runs its own services,
    /// and shares the infra; `db`, `test`), the worktrees of the connected repositories (`ls`,
    /// `clean`), and the agents and PRs on them (`agents`, `prs`).
    Dev {
        #[command(subcommand)]
        cmd: dev::Cmd,
    },
    /// The fleet on one screen, live: agents, hosts, worktrees, tasks, findings, resources, asks; `:` runs
    /// any command from it. `--all`: every instance on this machine.
    Tui {
        /// Every instance `agent-fleet instances` lists, each read from its own hub with its own
        /// token (or its replica), all named with their counts under the title; `[` and `]`
        /// switch the one on screen, which every action and command goes to. Refuses --hub,
        /// --token-file, AGENT_FLEET_HOME and AGENT_FLEET_CONFIG_DIR.
        #[arg(long)]
        all: bool,
    },
    /// Tasks: `add` claims (exclusive), `done` finishes, `rm` cancels or releases, `rename`
    /// changes the slug or title.
    Task {
        #[command(subcommand)]
        cmd: TaskCmd,
    },
    /// Goals: what should be true in the end. A name is `x` or `goal:x` (a-z, 0-9, -).
    Goal {
        #[command(subcommand)]
        cmd: GoalCmd,
    },
    /// The goals that are not closed: words, version, lead, state, what they wait for.
    Goals {
        /// Only those you lead.
        #[arg(long)]
        mine: bool,
    },
    /// Open a pull request, or comment on one, on a OneDev server. On GitHub use `gh`.
    Pr {
        #[command(subcommand)]
        cmd: PrCmd,
    },
    /// Dependencies between tasks: <task> is blocked by <on>.
    Dep {
        #[command(subcommand)]
        cmd: DepCmd,
    },
    /// Raise a blocker on a task. Prints the blocker id.
    Block {
        task: String,
        what: String,
        /// Who or what has to act: an agent or a task of the fleet, `human:<name>` for a person
        /// who operates it, or an outside party in your words, as `--owner "Acme support"`. The
        /// task says whom it waits for; with none named, that is not said.
        #[arg(long)]
        owner: Option<String>,
        /// The condition that clears it.
        #[arg(long)]
        until: Option<String>,
        /// When the hold ends (HH:MM today, or RFC 3339): the host tells you `WAKE` then, and
        /// your lead hears `HELD` only if you are still idle after it.
        #[arg(long, value_parser = parse_until)]
        wake_at: Option<DateTime<Utc>>,
        /// A local process it waits on (a lock holder): resolved once that process is gone.
        #[arg(long)]
        pid: Option<u32>,
    },
    /// Declare that this agent waits on something outside its tasks (its lead rings it HELD, not
    /// IDLE). Replaces its earlier wait; it lapses once the agent works again.
    Wait {
        /// What it waits for. Omit with --clear.
        reason: Option<String>,
        /// The condition or time that ends it.
        #[arg(long)]
        until: Option<String>,
        /// End its declared wait.
        #[arg(long, conflicts_with_all = ["reason", "until"])]
        clear: bool,
    },
    /// Signal processes safely: TERM, then KILL after --grace. Refuses agents, panes, the fleet's
    /// daemons and anything above them, your own ancestors and other agents' processes; kills
    /// only your own processes, orphans `doctor` proved, and processes the watch reported hung
    /// that a 5 s sample finds idle and no other agent's keep covers — a provable test daemon (a
    /// hub/host whose instance and data dir no registered instance owns, the dir under a temp
    /// root or your tree) counts as your own like anything else; so does a hub whose --db and
    /// --token-file are in your session's scratchpad and that no agent talks to. Your own includes what your
    /// pane started after you did, wherever it runs (its environment carries your pane), and an
    /// `agent-fleet` command there other than `hub`/`host` is no daemon. An agent program on a
    /// tmux server of your own (socket and its working directory in your scratch, the server
    /// started by you, nobody attached, no fleet agent's conversation) is your trial and may be
    /// ended; one whose conversation cannot be told is refused. Look first which conversation runs
    /// in its pane; only when it is none of the fleet's, and only as the one who started that tmux
    /// server: `tmux -S <full path of its socket> kill-server`, never without `-S`; otherwise ask
    /// your lead. A multiplexer server (tmux, screen and their like) is spared, and so is what runs
    /// in one without your mark: only a test server of your own, its socket in your scratch and
    /// nobody attached, may be ended. A refusal kills nothing and is logged.
    Kill {
        #[arg(required = true)]
        pids: Vec<u32>,
        /// Seconds between TERM and KILL.
        #[arg(long, default_value_t = 5)]
        grace: u64,
    },
    /// Declare a process on this host intentional: it — and each descendant of it,
    /// whatever the descendant's working directory — gets no ORPHAN verdict or kill
    /// suggestion while the keep holds — until `--until` passes, the process exits, the
    /// owning agent retires, or, with no `--until` set, the owner stays down past a
    /// restart's length. Only the agent
    /// whose assigned worktree it runs in, or its
    /// lead, may keep it. A process no worktree owns is kept for `--for` — default: the
    /// caller — and only the named agent itself, a domain-lead or the root-coordinator may
    /// write that keep. The keeper may be an agent of another host (a job it started here
    /// over ssh), given a token here that may post as it. `proc`, `ps` and `doctor` show it
    /// kept, with `--why`.
    Keep {
        /// The process to keep.
        pid: u32,
        /// Why it runs on purpose, e.g. "serving the review build".
        #[arg(long)]
        why: String,
        /// When the keep lapses: `HH:MM` today, local time, or an RFC 3339 timestamp.
        #[arg(long, value_parser = parse_until)]
        until: Option<DateTime<Utc>>,
        /// The agent the keep belongs to when no worktree owns the process; default: the
        /// caller. A full `agent:` id or the short name of an agent that is up. Only a
        /// domain-lead or the root-coordinator may name another agent.
        #[arg(long = "for")]
        for_agent: Option<String>,
    },
    /// Hand a folder of your own scratch to the fleet: this computer's host removes it, build
    /// output you are done with. It goes only when the folder is inside the scratch of the agent
    /// whose pane you run in (its folder of the fleet's, or the scratchpad of the Claude session
    /// that runs there), is a cargo target or Xcode derived data by what is in it, holds no git
    /// repository and no file of a secret's name, and no process has it open or works in it.
    /// Otherwise it stays, and the answer says why.
    HandOver {
        /// The folder.
        folder: PathBuf,
    },
    /// Run a command detached, in its own process group, recorded as this agent's job: the
    /// `AGENT_FLEET_JOB` env marker plus a `proc.detached` record (the leader's pid is the
    /// group id; its start time pins the record against pid reuse) attribute it and its whole
    /// subtree to you however it reparents — never an orphan, `ps` lists it, the watch covers
    /// it, and your retire stops the group. For long jobs — dev stacks, release gates — that
    /// must outlive the shell that started them. Output goes to <data dir>/run/<pid>.log.
    /// With `--heavy` and no `--detach` the command waits on the machine's heavy-job queue,
    /// then runs in the foreground with inherited stdio and its exit code.
    Run {
        /// Wait on the machine's heavy-job queue (`[heavy]` in the machine's root
        /// fleet.toml) before running; with no section set, runs at once.
        #[arg(long)]
        heavy: bool,
        /// Detach the job from this shell; required for a `run` without `--heavy` — only a
        /// heavy job may run in the foreground.
        #[arg(long, required_unless_present = "heavy")]
        detach: bool,
        /// With `--heavy`: print the queue instead: what runs, who waits and what holds the
        /// next one.
        #[arg(long, requires = "heavy", conflicts_with_all = ["detach", "cmd"])]
        list: bool,
        /// The command to run, after `--`.
        // No `allow_hyphen_values`: an unknown flag here would be queued as a command.
        #[arg(required_unless_present = "list", trailing_var_arg = true)]
        cmd: Vec<String>,
    },
    /// What a lowered pane's shell asks of itself on macOS (#2481): `low`, `not low` or
    /// `cannot read`. It reads no config and asks no hub.
    #[command(hide = true)]
    LowerCheck { pid: u32 },
    /// Hooks for agent harnesses.
    Hook {
        #[command(subcommand)]
        cmd: HookCmd,
    },
    /// Capacity rules for the resources hosts report.
    Resource {
        #[command(subcommand)]
        cmd: ResourceCmd,
    },
    /// Resolve a blocker by its id.
    Unblock {
        blocker: String,
        #[arg(long)]
        note: Option<String>,
    },
    /// From a chat outside the fleet: give the coordinator a task, in the person's own words
    /// (#2192). Prints its id and how to hear of it with `follow`.
    HandIn {
        /// `owner/name`.
        #[arg(long)]
        repo: String,
        /// What the chat's agent adds (files, guesses, a summary), kept apart from the words.
        #[arg(long)]
        note: Option<String>,
        /// `-` reads them from the standard input.
        #[arg(required = true)]
        words: Vec<String>,
    },
    /// Wait for the next news of a task handed in with `hand-in`: a question, or the report.
    /// Ends by itself after 110 minutes without any, and prints the command that waits on.
    Follow {
        task: String,
        /// Questions shown already, not told again.
        #[arg(long, value_delimiter = ',')]
        seen: Vec<String>,
        /// Do not wait: say where it stands.
        #[arg(long)]
        now: bool,
    },
    /// Raise a question (`ask <task> <question>`); answered elsewhere? `ask withdraw <id>` it.
    ///
    /// The asker withdraws its own card once it is answered elsewhere: `ask withdraw <id>
    /// --reason <why> --answer <what was said>`. `ls` lists the open asks, `show` prints one with
    /// its choices. Before it raises, `ask` shows the earlier answers of the task and of like
    /// words, and refuses a repeat without `--new-fact`.
    Ask {
        #[command(subcommand)]
        cmd: Option<AskCmd>,
        task: Option<String>,
        /// At most 300 characters; put the facts in --context and the choices in --option.
        question: Option<String>,
        /// The rule by which this is the operator's decision, e.g. "merge approval": a name of a
        /// fixed list, which `ask` prints when it is missing or another ("other" when none fits).
        /// The card shows it and the record groups on it. Required to raise an ask.
        #[arg(long)]
        rule: Option<String>,
        /// One sentence: why the rule applies here. Required to raise an ask.
        #[arg(long)]
        why: Option<String>,
        /// A question of your team that this card passes on to the operator (its ask id);
        /// repeatable. The operator's answer reaches its asker too.
        #[arg(long)]
        passes: Vec<String>,
        /// What changed since this was asked or decided. It gets past the refusal of a second
        /// card on the task within an hour, or of a question already answered, and past the
        /// lead after an "already decided"; the card shows it.
        #[arg(long = "new-fact", value_name = "WHAT CHANGED")]
        new_fact: Option<String>,
        /// An option the operator picks; repeatable. Its text is the button, so write it
        /// self-contained ("push the branch", not "b") and never restate the options in the
        /// question. "label — one-line detail" puts the detail under the label on the card,
        /// and a URL in the text links under the button.
        #[arg(long = "option")]
        options: Vec<String>,
        /// The recommended option: its text, or its label before " — ". It is the card's
        /// primary button.
        #[arg(long = "rec")]
        recommendation: Option<String>,
        /// Context shown under the question. A line holds at most 280 characters (links not
        /// counted) and one link. http(s) URLs and owner/repo#n become links, and a
        /// "Label: <url>" line becomes a link named by the label as written. Write one item per line:
        ///
        /// - owner/repo#101 developer tool: also deletes old test databases
        /// - owner/repo#102 two-way sync: users edit fields, the other side gets the change
        /// All are green and need one approval. This only asks for reviews; nothing merges.
        #[arg(long, verbatim_doc_comment, allow_hyphen_values = true)]
        // a list starts "- "
        // The example is as `ask` takes it: its last line stands right under the list.
        #[allow(clippy::doc_lazy_continuation)]
        context: Option<String>,
        /// A command for the operator to run goes here, never into the question, which says what
        /// it does in plain words; repeatable. The card shows each in its own block with a Copy
        /// button. One line, at most 1000 characters, no invisible characters. It is written
        /// into the context as `$ <machine>: <command>`.
        #[arg(long = "run", value_name = "COMMAND", allow_hyphen_values = true)]
        run: Vec<String>,
        /// The machine the `--run` commands are for [default: this one].
        #[arg(long, value_name = "MACHINE", requires = "run")]
        run_on: Option<String>,
        /// A picture (PNG, JPEG, GIF or WebP) the board shows on the card; repeatable. The ask
        /// is then sent, never spooled: its pictures go up right after it.
        #[arg(long = "image", value_name = "FILE")]
        images: Vec<PathBuf>,
        /// The lead who runs the work the question is about, named on the card: a full `agent:`
        /// id or the short name of an agent that is up [default: your own lead; you, when you
        /// are a lead; the task's lead, when you are the root coordinator; you, when there is none].
        #[arg(long)]
        lead: Option<String>,
        /// The issue or PR the question is about; without `--lead`, its task's lead is named
        /// [default: the task's issue].
        #[arg(long = "ref", value_name = "OWNER/REPO#N", value_parser = parse_reference)]
        reference: Option<String>,
        /// On a merge card: the option that is the yes, as its --option has it. Pressed on the
        /// board, it approves each --head; no other answer approves any. Such a card is sent at
        /// once or fails, never spooled.
        #[arg(long, value_name = "OPTION", requires = "heads")]
        merge_yes: Option<String>,
        /// A merge the --merge-yes option approves: the pull request at its full head sha;
        /// repeatable. The first one is the default of --ref.
        #[arg(long = "head", value_name = "OWNER/REPO#N@SHA", value_parser = parse_head, requires = "merge_yes")]
        heads: Vec<(String, MergeAsked)>,
    },
    /// Drop the notice of a red workflow by hand: for the run it named and every older one. For
    /// the coordinator and the repository's leads. A newer failure is told again.
    DismissRed {
        /// `<owner/repo>`
        repo: String,
        /// The workflow's name, as the notice gives it.
        workflow: String,
        /// The failed run the notice named.
        run: u64,
        /// Why; whoever heard of the red is told it.
        #[arg(long)]
        reason: String,
    },
    /// Search what was decided: answered cards, what was written down from a chat, notes. Every
    /// word has to match; only what still holds is shown. Look here before you ask.
    Decisions {
        #[arg(required = true)]
        words: Vec<String>,
        /// The same as JSON.
        #[arg(long)]
        json: bool,
    },
    /// What was typed in agents' panes and answered, kept with passwords and tokens masked:
    /// list it or forget it. An agent sees and forgets only its own pane's; a person at a
    /// terminal of their own, all.
    Said {
        #[command(subcommand)]
        cmd: SaidCmd,
    },
    /// Declare an agent's level of responsibility (root-coordinator, domain-lead,
    /// implementation-lead, implementer), or with no level show its role, its chain of leads
    /// and its direct reports.
    Role {
        /// `me`, a full `agent:` id, or the short name of an agent that is up.
        agent: String,
        /// `root-coordinator`, `domain-lead`, `implementation-lead` or `implementer`.
        #[arg(value_name = "LEVEL", value_parser = parse_level)]
        level: Option<Level>,
        /// Whom the agent reports to [default: the caller, when it is not the subject].
        #[arg(long, conflicts_with = "clear")]
        lead: Option<String>,
        /// What a domain lead owns, e.g. `payments`.
        #[arg(long, conflicts_with = "clear")]
        domain: Option<String>,
        /// Remove the agent's role.
        #[arg(long, conflicts_with = "level")]
        clear: bool,
        /// Name the agent the lead of this project, above the leads of its goals. The
        /// coordinator.
        #[arg(long, value_name = "PROJECT", hide = !crate::writers::WRITERS_ON,
              conflicts_with_all = ["level", "lead", "domain", "clear", "no_longer_leads"])]
        leads: Option<String>,
        /// The agent leads this project no more. The coordinator.
        #[arg(long, value_name = "PROJECT", hide = !crate::writers::WRITERS_ON,
              conflicts_with_all = ["level", "lead", "domain", "clear"])]
        no_longer_leads: Option<String>,
    },
    /// Spawn an agent on an issue, or with `--title` on work that has none: the machine's fleet.toml (`agent-fleet init`), or the project's own `.agent-fleet/fleet.toml`, picks the profile
    /// and host, the host agent runs it (worktree, env scrub, agent start, the brief) and
    /// answers `spawn.result`. Follows the hub until the result arrives (10 min). A refusal for
    /// the host's load or disk is queued, not lost: this host starts it once the limits allow.
    Spawn {
        /// `<owner/repo>#<issue>`, or `<owner/repo>` with `--title`
        target: String,
        /// What the work is, for a target with no issue: the task's title and `@@TITLE@@`.
        #[arg(long)]
        title: Option<String>,
        /// Start the reviewer of this PR, `<owner/repo>#<pr>`, and name it (`agent-fleet
        /// reviewer`): a lead or the root only. TARGET is then a repository, the profile defaults
        /// to `reviewer`, and the agent gets its own new worktree and branch. TARGET is the PR's
        /// own repository; another one is refused where the host can start the reviewer there.
        #[arg(long, value_name = "PR", conflicts_with_all = ["branch", "in_place"])]
        reviews: Option<String>,
        /// Extra context for the rules and the `@@SCOPE@@` token.
        #[arg(long)]
        scope: Option<String>,
        /// The agent's name [default: the profile's prefix + the issue number, or the title's words; for a domain-lead the title's words alone].
        #[arg(long)]
        name: Option<String>,
        /// The new worktree's branch [default: the name].
        #[arg(long, conflicts_with = "in_place")]
        branch: Option<String>,
        /// Run in the host's own checkout of the repo: no worktree, no branch. Retire closes the
        /// pane and never touches the checkout. The default for a domain-lead or root-coordinator;
        /// --branch opts out.
        #[arg(long)]
        in_place: bool,
        /// Send this file as the brief, as written, instead of rendering `.agent-fleet/brief.md`.
        #[arg(long)]
        brief: Option<PathBuf>,
        /// Skip the rules and use this profile.
        #[arg(long)]
        profile: Option<String>,
        /// The role whose model it takes, with `[classes]` in fleet.toml; its level and its
        /// brief stay as they are [default: by its level; with `--reviews` reader].
        #[arg(long, value_enum)]
        role: Option<crate::fleet_config::Role>,
        /// How hard an implementer's work is: with `[classes]`, the class of its model
        /// [default: ordinary].
        #[arg(long, value_enum)]
        estimate: Option<crate::fleet_config::Estimate>,
        /// Why this estimate, or why `--profile`: kept with the routing decision.
        #[arg(long)]
        reason: Option<String>,
        /// Spawn on this host [default: the rule's, else this machine].
        #[arg(long)]
        host: Option<String>,
        /// The agent.role level [default: the rule's, else implementer].
        #[arg(long, value_parser = parse_level)]
        level: Option<Level>,
        /// How long the task is expected to stay open (`30m`, `2h`, `1d`) before `SLOW` rings.
        #[arg(long, value_parser = parse_expect)]
        expect: Option<i64>,
        /// The kind of work, as you know it; kept beside what `assess` says of the title.
        #[arg(long, value_parser = crate::assess::KINDS)]
        kind: Option<String>,
        /// An extra brief token, `KEY=VALUE`. Repeatable.
        #[arg(long = "set", value_parser = parse_set)]
        set: Vec<(String, String)>,
        /// Print the decision and the rendered brief; write nothing.
        #[arg(long)]
        dry_run: bool,
        /// The goal the work is for [default: the one goal of your own open tasks]. Set once
        /// the agent is up, so not with --no-wait; a queued spawn sets it when its turn comes.
        #[arg(long)]
        goal: Option<String>,
        /// The work belongs to no goal: none is inherited, and a task that hangs on one is
        /// taken off it.
        #[arg(long, conflicts_with = "goal")]
        no_goal: bool,
        /// Write `spawn.requested` and return without waiting for the result.
        #[arg(long)]
        no_wait: bool,
        /// An MCP server the agent keeps besides its profile's `mcp`, by exact name; its host
        /// looks it up and fails the spawn on an unknown one. Claude only. Repeatable.
        #[arg(long, value_name = "NAME", value_parser = clap::builder::NonEmptyStringValueParser::new())]
        mcp: Vec<String>,
        /// Fail (exit 75) instead of queueing a spawn refused because the host is over its load,
        /// disk, memory or swap limit. Without it the refusal is queued: this host retries it
        /// until the limits allow, for up to 2 h, then tells you.
        #[arg(long)]
        no_queue: bool,
        /// The `spawn.queued` this request retries (`re` = its id): the host's own queue retry
        /// sets it, nothing else may.
        #[arg(long, hide = true, value_name = "ID")]
        queued: Option<String>,
    },
    /// Take a queued spawn out of the queue (`agent-fleet ps` lists them): only its requester.
    Unqueue {
        /// The `spawn.queued` event id.
        id: String,
    },
    /// Hand an agent's issue, branch and existing worktree to a new agent of `--to`
    /// (default: its profile's fallback; a domain lead whose profile has none keeps its own),
    /// then close the replaced agent's pane and workspace, not while its prompt line holds unsent
    /// text. `--dry-run` only says what it would do.
    Handoff {
        /// The agent: a name or full id with a spawn record.
        agent: String,
        /// The profile to hand to.
        #[arg(long = "to")]
        to: Option<String>,
        /// Added to the handoff note.
        #[arg(long)]
        note: Option<String>,
        /// A brief token, `KEY=VALUE`. Unlike `spawn`, it (and fleet.toml's `[vars]`) wins
        /// over the REF and TASK the agent's issue or tasks give; NAME, KIND, LEAD, HANDOFF
        /// and the other tokens the handoff sets itself stay its own. Repeatable.
        #[arg(long = "set", value_parser = parse_set)]
        set: Vec<(String, String)>,
        /// Once its recorded worktree is gone: hand over this tree instead, for example the one
        /// it works in now. It must be a live worktree a fleet spawn of the repo made, that no
        /// other agent works in or a newer spawn holds, and clean unless the agent works in it.
        #[arg(long, conflicts_with = "fresh")]
        worktree: Option<String>,
        /// Once its recorded worktree is gone: hand over a new worktree on the agent's branch
        /// (origin's if only origin has it, else from the base), as `spawn` makes one. Refused
        /// while the branch is checked out in a live tree.
        #[arg(long)]
        fresh: bool,
        /// Print what would be asked for (profile, model, host, worktree and the brief) or why it
        /// is refused; write nothing and ask for nothing. The host may still refuse the real one.
        #[arg(long)]
        dry_run: bool,
    },
    /// Close an agent and retire its worktree, locked: unsaved changes are saved as a patch
    /// first. A change no patch can hold, a new or changed secret, or an ignored note of its own
    /// in a tree with changes, stops the retire and is named to you and the agent's lead; `--decide` then says stash
    /// (takes the tree, secrets too) or keep, or delete, which is a person's alone. The answer
    /// names the ignored env files, keys, notes and pictures that went and are not as in the main
    /// checkout. fleet.toml's `retire` hook removes the tree, else `git worktree remove`
    /// (ignored files such as `target/` go with it). Run it on any host: it asks the agent's host
    /// through the hub, so the request and the host's result are in the log. An agent whose
    /// spawn record is gone still retires: the pane closes and it is down, and the answer
    /// names the tree it left and why.
    /// `--worktree <path>` instead retires a linked worktree by path, on this host — one a spawn's
    /// record, the marker spawn left in its git dir, or a `worktree.state` record headed at a
    /// sha a fleet PR ended on proves the fleet made. A live pane the hub
    /// has no agent for must be closed by hand first. A domain-lead or root-coordinator is a
    /// standing lead and is refused unless `--replace-lead <reason>` replaces it.
    /// `--pane-only` instead closes only the pane of an agent a handoff replaced — the leftover
    /// the handoff could not close; the worktree is the replacement's. For an agent on another
    /// host the retire is queued and the command returns at once: read the answer with
    /// `--result <event id>` (an agent that asked is also sent it). An agent needs the
    /// person's yes: `ask retire <agent>`, then `--card <id>`. Its lead needs none for an
    /// agent that the cleanup would take as it is.
    Retire {
        /// The agent: a name or full id.
        #[arg(required_unless_present_any = ["worktree", "result"], conflicts_with = "worktree")]
        agent: Option<String>,
        /// Print the answer to an earlier retire, named by the `retire.requested` id it printed.
        #[arg(long, value_name = "EVENT_ID", conflicts_with_all = ["agent", "worktree", "decide", "replace_lead", "pane_only"])]
        result: Option<String>,
        /// A worktree to retire by path instead, locally and with no agent lifecycle record.
        /// The tree still has to prove the fleet made it: a spawn's record, the marker a
        /// spawn left in its git admin dir, or a `worktree.state` record headed at a sha a
        /// fleet PR ended on.
        #[arg(long)]
        worktree: Option<String>,
        /// With --worktree: carry out a give-up of a tree with no owner, on the host's record
        /// that you were asked about it, that you are the root coordinator, or that the operator
        /// gave it up. It must be clean and pushed. An idle shell's pane in it is closed; an idle
        /// shell outside every pane is left running. Who runs it is the agent of this pane: --as
        /// is not read, so over ssh only what the operator gave up goes.
        #[arg(long, requires = "worktree", conflicts_with_all = ["decide", "agent", "result", "replace_lead", "pane_only"])]
        give_up: bool,
        /// With --give-up: the tree is on this other host. Asks that host through the hub, waits
        /// for its answer and prints it; the path is that machine's. It judges the asker by the
        /// same record: the agent of this pane, else this machine's host. --as is not read.
        #[arg(long, requires = "give_up", value_name = "HOST", conflicts_with_all = ["decide", "agent", "result", "replace_lead", "pane_only"])]
        host: Option<String>,
        /// What to do with unsaved changes: delete, keep, or stash. Without it they are saved as
        /// `stash` does, and a new or changed secret, or an ignored note of the tree's own, keeps it.
        #[arg(long)]
        decide: Option<retire::Decide>,
        /// Replace a standing lead (domain-lead or root-coordinator); the reason is logged.
        #[arg(long, value_name = "REASON", conflicts_with = "worktree")]
        replace_lead: Option<String>,
        /// Only of an agent a handoff replaced: close its pane — the leftover the handoff or a
        /// lead could not close — and nothing else; the worktree is the replacement's.
        #[arg(long, conflicts_with_all = ["worktree", "decide", "replace_lead"])]
        pane_only: bool,
        /// The person's yes, which an agent needs: the card `ask retire` raised about this
        /// agent, answered yes by a press. It serves one retire. With --worktree --give-up
        /// --host: the card that asked to delete that one scratch folder of a gone agent; the
        /// root coordinator alone, and the host checks the card and the folder.
        #[arg(long, value_name = "CARD", conflicts_with_all = ["result", "pane_only"])]
        card: Option<String>,
    },
    /// Restart an agent's program (to apply an update) and resume the same session in the same
    /// pane, with the arguments it ran with; the pane's shell keeps its environment. The
    /// agent's host does it, once the agent's turn has ended (it waits 10 min at most, and never
    /// interrupts). Refused, with the reason, over an unsent draft, a missing directory, no known
    /// session, a running background shell or a program other than claude and codex, on herdr
    /// only. An agent that does not come back: its lead gets the command that recovers it.
    /// The agent itself, its lead chain, the root coordinator or a person at a shell may.
    /// Restarting yourself returns at once and happens when your turn ends.
    Restart {
        /// The agent: a name or full id.
        #[arg(required_unless_present = "all", conflicts_with = "all")]
        agent: Option<String>,
        /// This host's agents, one at a time, without the caller: a refused one is skipped and
        /// listed at the end; the first that does not come back stops the run.
        #[arg(long)]
        all: bool,
        /// An MCP server the agent gets besides the ones it runs with, by exact name; an unknown
        /// one is refused and the agent left as it was. Claude only. Repeatable.
        #[arg(long, value_name = "NAME", conflicts_with = "all", value_parser = clap::builder::NonEmptyStringValueParser::new())]
        mcp: Vec<String>,
    },
    /// Say whose a worktree is, when the fleet has no record of it (`claim`).
    Worktree {
        #[command(subcommand)]
        cmd: WorktreeCmd,
    },
    /// Re-register a live herdr pane as the named agent the hub lost (its name was dropped when
    /// it restarted in the pane). Run in a herdr pane of the same session. Refuses a pane another
    /// agent holds and a name already up in another pane. For an agent that is up and has no
    /// spawn record: `take-in`.
    Adopt {
        /// The herdr pane id, e.g. `w1:p1`.
        pane: String,
        /// The agent's name.
        name: String,
    },
    /// Give an agent somebody started by hand the record a spawn would have left, so that it can
    /// hand itself over like any other. Its lead, a lead above it, the coordinator or a person runs
    /// it, never the agent itself, on the agent's machine, and so agrees that a later handover
    /// closes its pane. It prints how the agent was started and how the profile starts its
    /// successor; where that one may ask a person less, by its arguments or its environment, only a
    /// person takes it in. The fleet still never closes it by itself. For a pane whose name was
    /// lost: `adopt`.
    TakeIn {
        /// The agent, by its short name or full id.
        agent: String,
        /// The profile of its repository's fleet.toml that it counts as and its successor starts
        /// with.
        #[arg(long)]
        profile: String,
        /// Its lead, when its role names none.
        #[arg(long)]
        lead: Option<String>,
    },
    /// Claim a worktree you made on another host (over ssh) as yours: `retire` names it in its
    /// answer, and removes nothing on the claim. Only an agent may claim, for itself.
    ClaimTree {
        /// The host the tree is on.
        host: String,
        /// The tree's absolute path on that host.
        tree: String,
    },
    /// Rename a live agent in the hub and in herdr together: `ps`, doorbells and `tell` use the
    /// new name, the old one still reaches it, and its task, roles, keeps and PR stay with it.
    /// Its worktree and branch keep their names. The agent itself, its lead chain, its own
    /// domain's lead or the root coordinator may; a name already up or still named by a record,
    /// one herdr refuses, or an agent on a host too old to follow renames is refused. A name only
    /// earlier sessions of the same job left is taken over with its records. So is one only this
    /// same session's own tells name, from a time its herdr pane alone was called so.
    Rename {
        /// The agent: its short name or full id, old or new.
        agent: String,
        /// The new name: a lowercase letter, then lowercase letters, digits, `-` or `_`, 1-32
        /// characters.
        new_name: String,
    },
    /// Give a PR's verdict: writes `review.verdict` — the only evidence `merge` reads — and,
    /// only when the fold keeps it, posts the `VERDICT:` comment as the human-readable trail.
    /// The fold counts it when the writer is the reviewer the host spawned for the PR at this
    /// sha, the one `agent-fleet reviewer` named, or a lead or root when the PR's author is known (a
    /// READY tell names it). The author's own verdict is refused, naming its writer: the
    /// implementer's or, when no worker announced the PR, that of the lead that did. A CHANGES
    /// is a veto anyone may write. In a herdr pane the writer is the
    /// pane's agent; a `--as` that disagrees is refused.
    Verdict {
        /// `<owner/repo>#<pr>`.
        target: String,
        /// `READY` or `CHANGES`.
        verdict: String,
        /// The reviewed head's full sha (40 hex digits).
        sha: String,
    },
    /// Name the reviewer of a PR (`review.named`, #1265): a lead or the root only, never the PR's
    /// author or yourself. It holds for every later head of the PR until it ends: that agent's
    /// `review-posted` settles the review owed and its verdict counts. A later naming replaces it.
    Reviewer {
        /// `<owner/repo>#<pr>`.
        target: String,
        /// The reviewer: its short name while it is up, or its full agent id.
        agent: String,
    },
    /// Record the independent reviewer's posted review: the durable `review.posted` evidence
    /// `merge` reads. The reviewer still posts its findings on the PR as the human-readable
    /// trail; this event is what the fold keeps. Only the reviewer the lifecycle names for the
    /// PR at this sha, or the one `agent-fleet reviewer` named, counts.
    ReviewPosted {
        /// `<owner/repo>#<pr>`.
        target: String,
        /// The reviewed head's full sha (40 hex digits).
        sha: String,
        /// The findings count the review comment's last line carries.
        findings: u64,
    },
    /// Merge an approved PR (or, with `--batch`, several checked together): only when the PR lifecycle keeps a `review.verdict` READY at the
    /// head sha (a READY at an ancestor sha carries across clean merges of the base) written by
    /// the PR's reviewer, a lead or a root — never by the PR's own implementer — its head is
    /// still `sha`, a due independent reviewer has written `review.posted` and everybody else asked
    /// to review that sha has answered or had 30 minutes, which the merge waits for (unless
    /// `--skip-review <reason>` overrides), no submodule pin moves backwards, and the
    /// repository's gate (`[merge] gate` in the base branch's fleet.toml) and its required
    /// checks pass (a required check cancelled before any step of its job ran is re-run once per
    /// merge); then `gh pr merge --squash --match-head-commit`, never `--admin`. `[merge] host`
    /// names the host it runs on, asked through the hub.
    Merge {
        /// `<owner/repo>#<pr>`; with `--batch`, `<owner/repo>`.
        target: String,
        /// The approved head sha (7 to 40 hex digits).
        #[arg(required_unless_present = "batch")]
        sha: Option<String>,
        /// Check the repository's approved PRs as one stack and merge those it covers, instead
        /// of one PR.
        #[arg(long, conflicts_with_all = ["sha", "allow_pin_rewind", "skip_review"])]
        batch: bool,
        // No `requires = "batch"` on these three: clap drops one whose argument conflicts with one
        // given, as `--batch` does with the sha (#2906). `cli::merges::batch_only` refuses.
        /// The most PRs one batch takes [default: 4].
        #[arg(long)]
        max: Option<usize>,
        /// The batch's PRs, merged in this order; one that may not is said and left out.
        #[arg(long, value_delimiter = ',', value_name = "PR")]
        only: Vec<u64>,
        /// Print the batch this run would take, and do nothing.
        #[arg(long)]
        dry_run: bool,
        /// Let a submodule pin move backwards, with the reason printed.
        #[arg(long, value_name = "REASON")]
        allow_pin_rewind: Option<String>,
        /// Merge without a due independent review, with the reason printed, posted and logged.
        #[arg(long, value_name = "REASON")]
        skip_review: Option<String>,
    },
    /// Ring an agent's doorbell: `[fleet <from>→<to>] TYPE ref: text (ack <id>)`.
    /// An `ASK` or `BLOCKED` to the root or a lead also raises the ask or blocker on its task (the
    /// one REF names, if yours or your report's, else your one open task); re-sent, not again.
    /// A `READY` must name its pull request as `<owner/repo>#<pr>`, in REF or in the text,
    /// and the PR's head sha in the text.
    /// One that does not move the PR, as another agent is its implementer, is sent with a note
    /// on stderr of what is missing.
    Tell {
        /// An agent that is up (full id or short name), or `coordinator`: the root coordinator,
        /// whoever holds the role when the message is delivered. `peer:<hub>/<name>`: one of
        /// another hub (`peer add`), with words only.
        agent: String,
        /// An agent's tell kind (`READY`, `DONE`, `ASK`, `BLOCKED`, `FYI`, `STOP`, `HOLD`, ...);
        /// any case. Another, or one only the fleet sends, is refused with the list.
        #[arg(value_name = "TYPE")]
        kind: String,
        #[arg(value_name = "REF")]
        reference: String,
        #[arg(required = true, num_args = 1.., trailing_var_arg = true)]
        text: Vec<String>,
        /// Send a DONE, MERGED, READY or REPORT past unread tells (emergency; the text records it).
        /// Put it before the text: after it, it is part of the text.
        #[arg(long)]
        force: bool,
        /// With `GO`: the goal of the task REF names, else of the agent's one open task. Put it
        /// before the text.
        #[arg(long)]
        goal: Option<String>,
        /// To another hub: the id of the tell this `ANSWER` or `ACK` answers. Without it every
        /// open one with the same REF is answered. Put it before the text.
        #[arg(long, value_name = "ID")]
        answers: Option<String>,
    },
    /// Tell an audience: exactly one of `--all`, `--repo`, `--holders` (with `--host` to narrow it),
    /// `--host` or `--leads`. Only the root coordinator and domain leads send it; from any other
    /// agent it goes to its lead as one `ASK` carrying the audience, type and text.
    Broadcast {
        #[arg(long, conflicts_with_all = ["repo", "holders", "host", "leads"])]
        all: bool,
        /// Every agent of this `owner/repo`.
        #[arg(long, value_name = "OWNER/REPO", conflicts_with = "holders")]
        repo: Option<String>,
        /// The holders and waiters of this resource (a lock the hosts watch).
        #[arg(long, value_name = "RESOURCE")]
        holders: Option<String>,
        /// Every agent on this host; with `--holders`, only that host's resource.
        #[arg(long, value_name = "HOST")]
        host: Option<String>,
        /// The root coordinator and the domain and implementation leads that are up.
        #[arg(long, conflicts_with_all = ["all", "repo", "holders", "host"])]
        leads: bool,
        #[arg(value_name = "TYPE")]
        kind: String,
        #[arg(value_name = "REF")]
        reference: String,
        #[arg(required = true, num_args = 1.., trailing_var_arg = true)]
        text: Vec<String>,
    },
    /// Read your own tells: every one sent to you (or to a role you hold) not read yet, delivered
    /// or not, oldest first with its original sender and time; each is then acked (`msg.read`),
    /// so it stops being rung again. Run it at every turn start, and never cut its output: what
    /// you cut away counts as read.
    Read {
        /// Show tells already read, whole, and change nothing: the last 30, or more when the last
        /// `read` marked more. A tell read over 24 hours ago is gone.
        #[arg(long)]
        again: bool,
    },
    /// Your tells and where each is: `sent` (waiting for a ring), `unread <age>` (delivered, not
    /// read yet), `read`, `dead-lettered` or `dropped`. One to an agent of another hub is
    /// `sent`, `delivered`, `read`, `answered` or `failed`.
    Sent {
        /// Every agent's tells to and from other hubs, the unanswered first.
        #[arg(long)]
        across: bool,
    },
    /// Slow work now: per lead the five open tasks furthest past their expected time, the
    /// blocked chains and the open asks. The root gets the same text once a day as `DIGEST`.
    Digest,
    /// The leads that are up: whether each is free, busy or overloaded, with its numbers, and
    /// which is no longer needed. `--for` names the lead new work goes to. It starts nobody.
    Leads {
        /// Only the leads of this repository, `owner/name`.
        #[arg(long)]
        repo: Option<String>,
        /// An issue (`owner/name#12`, or `12` with `--repo`), or what is to be done, in words.
        #[arg(long = "for", value_name = "WHAT")]
        work: Option<String>,
    },
    /// How long a task may take, by rules from the record (#2198): the usual time and the slow
    /// quarter of its repository, and of the tasks alike it; and what kind its title says.
    Assess(assess::Args),
    /// Scorecard per routing profile (or agent program): speed, quality and predictability,
    /// computed from the events the hub already logs. `--log` prints the fleet's own vitals
    /// instead: doorbell latency and loss, event lag, host and hub load.
    Stats {
        /// Window back from now: `90s`, `30m`, `24h`, `7d`. Default `14d` (`24h` with `--log`).
        #[arg(long, value_parser = parse_window)]
        since: Option<i64>,
        /// One row per routing profile, per agent program, or per agent (with what its process tree held).
        #[arg(long, value_enum, default_value = "profile")]
        by: scorecard::By,
        /// Fleet vitals instead of the scorecard.
        #[arg(long)]
        log: bool,
        /// Per project instead: READY to merged lead time (7 days), PRs waiting for review now,
        /// idle seat-hours today.
        #[arg(long, conflicts_with_all = ["log", "wakes"])]
        flow: bool,
        /// The disk space the fleet cleared: total, since when, by day and by kind, how many
        /// cleanups and the averages. All of the log, not a window.
        #[arg(long, conflicts_with_all = ["log", "flow", "wakes", "since"])]
        disk: bool,
        /// What the fleet did over 7 days, 30 days and all of the log: PRs merged and sent back,
        /// READY to merged, and the questions to the operator and to each lead.
        #[arg(long, conflicts_with_all = ["log", "flow", "disk", "wakes", "since"])]
        did: bool,
        /// Tokens spent: per task, per lead with its team, and per day and model, output and
        /// input apart. The last `--since` days, `14d` by default; 90 days are kept.
        #[arg(long, conflicts_with_all = ["log", "flow", "disk", "did", "wakes"])]
        tokens: bool,
        /// With `--tokens`: input as new input, cache write and cache read.
        #[arg(long, requires = "tokens")]
        parts: bool,
        /// Tells and tokens per merged pull request, day by day over the whole UTC days before
        /// today: the last `--since` days, `7d` by default. Tokens are kept 90 days.
        #[arg(long, conflicts_with_all = ["log", "flow", "disk", "did", "tokens", "wakes"])]
        per_pr: bool,
        /// Count the root coordinator's wakes in `--from`..`--to` of this hub log (its
        /// `hub.db`, opened read-only, no hub needed): as logged and as #812's rules give them.
        /// Counts only.
        #[arg(long, value_name = "HUB_DB", requires_all = ["from", "to"], conflicts_with = "log")]
        wakes: Option<PathBuf>,
        /// Start of the `--wakes` window, RFC 3339 (`2026-12-16T20:37:00Z`).
        #[arg(long, value_parser = parse_time, requires = "wakes", conflicts_with_all = ["log", "flow", "disk", "did", "tokens", "per_pr"])]
        from: Option<chrono::DateTime<chrono::Utc>>,
        /// End of the `--wakes` window, RFC 3339.
        #[arg(long, value_parser = parse_time, requires = "wakes", conflicts_with_all = ["log", "flow", "disk", "did", "tokens", "per_pr"])]
        to: Option<chrono::DateTime<chrono::Utc>>,
        /// The root digest window `--wakes` replays, in seconds (`[tells] digest_sec`).
        #[arg(long, default_value_t = 300, requires = "wakes")]
        digest_sec: u64,
        #[arg(long)]
        json: bool,
    },
    /// What the log says of a process on this host: `hung`, `kept` (an agent declared it
    /// intentional, or a service unit owns it: `kept: service <unit>`), `orphan`, `waiting` (in a
    /// lock's queue), `no report` (not hung, or not watched), or `gone`.
    Proc { pid: u32 },
    /// What needs a look: stale, hung or heavy agents, duplicate work, forgotten worktrees,
    /// unpushed commits, runaway process groups no agent or gate owns (`hog`).
    Doctor {
        #[arg(long)]
        json: bool,
        /// Close each `orphan-pr` a newer merged PR supersedes (comment, branch kept) and tell the
        /// root coordinator about the others (not again while its last tell is pending).
        #[arg(long)]
        apply: bool,
        /// Only say who of the agents up on this machine would come back if the multiplexer's
        /// server ended now, and why not. Reads this machine's files and the log; changes nothing.
        #[arg(long, conflicts_with_all = ["json", "apply"])]
        comeback: bool,
        /// Say that the passages this machine's `brief.md` or `coordinator.md` lacks now are
        /// left out on purpose: they are not named again, one the shipped text adds or words anew
        /// is. Lists what it marks. A person, or the coordinator.
        #[arg(long, value_name = "FILE", value_parser = ["brief.md", "coordinator.md"], requires = "why", conflicts_with_all = ["json", "apply", "comeback"])]
        left_out: Option<String>,
        /// Why they are left out, kept beside them with who said so and when.
        #[arg(long, requires = "left_out")]
        why: Option<String>,
    },
    /// One-shot #785 migration: end every open task the record already decided — one whose
    /// GitHub record closed, a bare task whose owner is gone, or a task of a repository no
    /// live host serves — and print the counts of each kind and of what stays. A dry run
    /// until `--apply`; run it as the root coordinator.
    Migrate {
        /// Write the ends it lists instead of only counting them.
        #[arg(long)]
        apply: bool,
    },
    /// Load-test a throwaway in-process hub: post latency, throughput, follower lag, 409 races.
    Bench {
        #[arg(long, default_value_t = 1000)]
        events: usize,
        #[arg(long, default_value_t = 8)]
        concurrency: usize,
    },
    /// Work an agent proposes, and what becomes of it.
    #[command(hide = !crate::writers::WRITERS_ON)]
    Proposal {
        #[command(subcommand)]
        cmd: ProposalCmd,
    },
    /// The one order the queues go by: the open tasks of goals, the first first, and what
    /// waits now. Changed with `goal before` and `task before`.
    #[command(disable_help_subcommand = true)]
    Priority {
        #[arg(long)]
        json: bool,
        #[command(subcommand)]
        cmd: Option<PriorityCmd>,
    },
    /// The folded state.
    State {
        #[arg(long, required = true)]
        json: bool,
    },
    /// The board in the browser (live, every status), or with --text here. Over ssh: the line
    /// that opens it on your own computer.
    Ui {
        /// Print the board here instead of opening it in the browser.
        #[arg(long)]
        text: bool,
        /// Print the board's address instead of opening it (the token is not in it).
        #[arg(long, conflicts_with = "text")]
        url: bool,
        /// Print an address that signs a browser in once, within 10 minutes: for a chat. Of the
        /// fleet's agents, only the coordinator may.
        #[arg(long, conflicts_with_all = ["text", "url"])]
        link: bool,
    },
    /// Pair a phone with this hub: prints a QR code and a link, good for 10 minutes and one
    /// phone. Only in a terminal of your own.
    Pair,
    /// The phones paired with this hub and when each was last seen.
    Devices {
        #[command(subcommand)]
        cmd: Option<DevicesCmd>,
    },
}

/// Taking a found T3 Code chat into the fleet, and giving it back (#2193).
#[derive(clap::Args, Debug)]
pub(crate) struct FoundChange {
    /// Ask the person about chats to take in: raises the card under this task, which says what
    /// changes for them. Then `--take` each line on its yes.
    #[arg(long, value_name = "TASK", requires = "chat", conflicts_with_all = ["take", "release"])]
    pub propose: Option<String>,
    /// With `--propose`, once for each chat: `<id> <started> <name> <owner/repo> <profile> <lead>`.
    /// `<id>` and `<started>` are `id` and `since` of `--json`; `<name>` a short new agent name
    /// from the title; `<profile>` one of the repository's fleet.toml; `<lead>` a lead that is up,
    /// or the coordinator. The task is one of yours (`task add` makes one).
    #[arg(long, value_name = "LINE", requires = "propose")]
    pub chat: Vec<String>,
    /// Take this chat in, by its id. It needs every option below, and the person's yes: the card
    /// of `--propose` that names it, answered `Take them in`.
    #[arg(long, requires_all = ["started", "name", "repo", "profile", "lead", "card"])]
    pub take: Option<String>,
    /// When the chat started, as `found --json` says it.
    #[arg(long, requires = "take")]
    pub started: Option<String>,
    /// Its agent's name, one no agent had before.
    #[arg(long, requires = "take")]
    pub name: Option<String>,
    #[arg(long, requires = "take")]
    pub repo: Option<String>,
    #[arg(long, requires = "take")]
    pub profile: Option<String>,
    #[arg(long, requires = "take")]
    pub lead: Option<String>,
    /// The `ask.raised` id of the card the person answered.
    #[arg(long, requires = "take")]
    pub card: Option<String>,
    /// The host session it is an agent of; default: its lead's, on this machine.
    #[arg(long)]
    pub session: Option<String>,
    /// Give the taken chat of this name back. The chat itself is not touched.
    #[arg(long, conflicts_with = "take")]
    pub release: Option<String>,
}

#[derive(Subcommand)]
pub(crate) enum DevicesCmd {
    /// Forget a phone: its open connections close at once.
    Remove { name: String },
}

fn parse_expect(s: &str) -> Result<i64, String> {
    let n = parse_window(s)?;
    (n > 0)
        .then_some(n)
        .ok_or_else(|| format!("not a positive duration: {s}"))
}

fn parse_time(s: &str) -> Result<chrono::DateTime<chrono::Utc>, String> {
    s.parse()
        .map_err(|e| format!("{s}: not an RFC 3339 time ({e})"))
}

fn parse_window(s: &str) -> Result<i64, String> {
    let (n, unit) = s.split_at(s.find(|c: char| !c.is_ascii_digit()).unwrap_or(s.len()));
    let n: i64 = n.parse().map_err(|_| format!("not a window: {s}"))?;
    match unit {
        "" | "s" => Ok(n),
        "m" => Ok(n * 60),
        "h" => Ok(n * 3600),
        "d" => Ok(n * 86400),
        _ => Err(format!("unknown unit in {s}; use s, m, h or d")),
    }
}

#[derive(Subcommand)]
pub(crate) enum ApiCmd {
    /// Print the JSON Schema of events and state.
    Schema,
    /// Print the state folded from the events at or after `--since-ms` (unix ms; the whole log
    /// by default) of the event log at `db`, as JSON. Opens the log read-only.
    Fold {
        db: PathBuf,
        #[arg(long, default_value_t = 0)]
        since_ms: u64,
    },
    /// Fold the log at `db` with this binary and with `--against` (main's), print the state paths
    /// that differ (never values) and exit non-zero if any do. For the merge gate.
    Replay {
        db: PathBuf,
        #[arg(long)]
        against: PathBuf,
        #[arg(long, default_value_t = 7)]
        days: u32,
    },
}

/// The roles `rules --show` prints.
#[derive(Clone, Copy, Debug, clap::ValueEnum)]
pub(crate) enum RoleName {
    Implementer,
    GoalLead,
    ProjectLead,
    Coordinator,
}

#[derive(Subcommand)]
pub(crate) enum CoordinatorCmd {
    /// Hand the root-coordinator role to a fresh Claude session in this herdr pane, under the same
    /// name, so its role and unread tells carry over. Run it as the coordinator, after writing
    /// the handover (open asks, in-flight work, decisions pending, standing leads) to
    /// `coordinator-handover.md` in the config dir. Then end the turn: once this session is
    /// idle it gets `/exit`, and a new one starts in the pane with the coordinator prompt plus
    /// the handover. The swap's progress goes to `coordinator-rotate.log` beside it.
    Rotate {
        /// The detached second half: the pane to swap the session in.
        #[arg(long, hide = true, value_name = "PANE")]
        finish: Option<String>,
    },
    /// Take off the record of an earlier coordinator that may still run, where it can never be
    /// read as ended. A person types it at a terminal; until then no coordinator is started.
    Forget,
    /// Snapshot host pressure, quota exhaustion, probes and open PRs; tell the coordinator only
    /// when the snapshot changed. This is the cheap script a scheduler runs instead of a model turn.
    Tick {
        /// Print the diff; write no snapshot and send no tell.
        #[arg(long)]
        dry_run: bool,
        /// Store this snapshot as the baseline without waking the coordinator.
        #[arg(long, conflicts_with = "dry_run")]
        baseline: bool,
    },
    /// Move the coordinator into a T3 Code chat, or back. A person types it at a terminal: the
    /// chat asks them before it runs a command or changes a file. The other agents stay where
    /// they are.
    Move {
        /// Where to: `t3code`, or `herdr` to come back.
        #[arg(long, value_parser = ["t3code", "herdr"])]
        to: String,
    },
    /// What the new coordinator chat runs first.
    #[command(hide = true)]
    Claim { word: String },
}

#[derive(Subcommand)]
pub(crate) enum GateCmd {
    /// A gate run begins; prints `gate.started <run>`.
    Started {
        /// Which gate, e.g. `release`.
        gate: String,
    },
    /// One lane of a run ended.
    Lane {
        /// The run id `started` printed.
        run: String,
        name: String,
        #[arg(value_parser = ["green", "red", "waived"])]
        result: String,
        /// How long the lane ran, in seconds.
        secs: u64,
    },
    /// The run ended at a commit with a verdict.
    Finished {
        /// The run id `started` printed.
        run: String,
        /// The commit the gate ran against.
        sha: String,
        #[arg(value_parser = ["green", "red"])]
        verdict: String,
    },
}

#[derive(Subcommand)]
pub(crate) enum RepoCmd {
    /// Record `<dir>`'s checkout (default: the one holding the current directory) as
    /// `<owner/repo>`'s. Refuses a directory outside a git checkout and a checkout whose
    /// `origin` remote is another repository. Lists the checkout's Claude and Codex skills that
    /// drive terminals (herdr, tmux, cmux).
    Add {
        /// `owner/repo`.
        repo: String,
        dir: Option<PathBuf>,
        /// The `origin` is on no forge: connect it with none, only git (no pull requests,
        /// issues or checks). Written to `[forge]` of fleet.toml.
        #[arg(long, conflicts_with = "forge")]
        no_forge: bool,
        /// The server of its own the repository is on [asked on a terminal when `origin` is not
        /// on GitHub].
        #[arg(long, value_parser = ["gitlab", "onedev", "none"])]
        forge: Option<String>,
        /// The project's address there, `https://<server>/<project path>`.
        #[arg(long, requires = "forge", conflicts_with = "no_forge")]
        url: Option<String>,
        /// A job a merge wants a green build of; repeatable. With none, nothing is merged there.
        #[arg(long = "required-job", requires = "forge", conflicts_with = "no_forge")]
        required_jobs: Vec<String>,
    },
    /// The connected repositories, their checkouts and a word on their scripts.
    Ls,
    /// What each repository reads differently now that fleet.toml is read per key (the machine's
    /// `[merge.repos]` section, the repository's file, the machine's file, built in): before,
    /// after and from where. A value that would loosen a gate or a protection is not taken.
    /// It changes nothing.
    Rules {
        /// `owner/repo` [default: every connected one].
        repo: Option<String>,
    },
    /// Which command of a repository the fleet uses to prepare a new worktree, clean up after a
    /// worktree, clean leftovers and list what is left, and why one cannot be used. "Not known":
    /// the fleet uses none, and the repository may still have one. Runs none of them.
    Check {
        /// `owner/repo` [default: every connected one, and the checkout you stand in].
        repo: Option<String>,
    },
    /// Have one of your agents set a repository up for the fleet: it finds how the project is
    /// prepared, tested and cleaned, and has the fleet use those commands, in one pull request for
    /// you to look at. `--print` and `--write` give you the starting points instead.
    #[command(group(clap::ArgGroup::new("what").args(["print", "write"])))]
    Sample {
        /// `owner/repo` [default: the checkout you stand in].
        #[arg(conflicts_with = "what")]
        repo: Option<String>,
        /// The agent's profile [default: what the rules pick].
        #[arg(long, conflicts_with = "what")]
        profile: Option<String>,
        /// Start it without asking.
        #[arg(long, conflicts_with = "what")]
        yes: bool,
        /// Print one.
        #[arg(long, value_parser = ["ready", "retire", "clean", "left", "brief"])]
        print: Option<String>,
        /// Put the missing scripts into the checkout you stand in. Overwrites, commits and
        /// pushes nothing.
        #[arg(long)]
        write: bool,
    },
    /// Disconnect a repository; its checkout is left alone. Its open tasks end canceled —
    /// the record is out of this machine's sight — unless another live host still serves it,
    /// and only what the caller's identity may end (run as the coordinator for all of it).
    Rm { repo: String },
}

#[derive(Subcommand)]
pub(crate) enum PrCmd {
    /// The pull request of the branch you stand on, made if none is open. The branch must be
    /// pushed, with the server at your commit.
    Open {
        /// As in `[forge]`, e.g. team/app.
        repo: String,
        #[arg(long)]
        title: String,
        /// The description, from a file; `-` reads stdin.
        #[arg(long)]
        body_file: Option<PathBuf>,
        /// The branch it goes into; the default branch unless said.
        #[arg(long)]
        base: Option<String>,
    },
    /// Comment on a pull request, under your agent's name.
    Comment {
        repo: String,
        number: u64,
        /// The text, from a file; `-` or nothing reads stdin.
        #[arg(long)]
        body_file: Option<PathBuf>,
    },
}

#[derive(Subcommand)]
pub(crate) enum PriorityCmd {
    /// Put a project before another one; with no other, last of the placed ones. The
    /// coordinator. What the person placed, only the person moves.
    #[command(hide = !crate::writers::WRITERS_ON)]
    Before {
        project: String,
        before: Option<String>,
    },
}

#[derive(Subcommand)]
pub(crate) enum ProposalCmd {
    /// The proposals that wait: not decided, and accepted with no outcome yet. `--project`
    /// shows one project's.
    Ls {
        /// Declined and ended ones too.
        #[arg(long)]
        all: bool,
        #[arg(long)]
        json: bool,
    },
    /// Propose work: any agent.
    Add {
        /// Its name from here on, taken once (at most 100 characters).
        name: String,
        /// The work (at most 500 characters).
        text: String,
        /// What it brings (at most 500 characters).
        #[arg(long)]
        gain: Option<String>,
        /// What it costs (at most 500 characters).
        #[arg(long)]
        cost: Option<String>,
        /// Take a typed --project that no connected repository, task or goal has yet.
        #[arg(long)]
        new_project: bool,
    },
    /// Take a proposal: the coordinator or a lead. It starts nothing.
    Accept {
        name: String,
        /// The goal it became.
        #[arg(long)]
        goal: Option<String>,
        /// The task it became.
        #[arg(long)]
        task: Option<String>,
    },
    /// Turn a proposal down: the coordinator or a lead.
    Decline {
        name: String,
        /// At most 500 characters.
        why: Option<String>,
    },
    /// Say what came of an accepted proposal: the coordinator or a lead.
    End {
        name: String,
        /// At most 500 characters.
        outcome: String,
    },
}

#[derive(Subcommand)]
pub(crate) enum GoalCmd {
    /// Write down what the person said in a chat: `<goal> ["<question>"] "<answer>"`. The
    /// coordinator, or a lead for its own goals and projects. It is no approval.
    Decide {
        /// The goal, the question where one was asked, and what the person said. `-` for the
        /// last reads it from the standard input.
        #[arg(required = true, num_args = 1..=3)]
        words: Vec<String>,
        /// It holds for the whole project, not one goal: give no goal.
        #[arg(long)]
        whole_project: bool,
        /// Take a typed --project that no connected repository, task or goal has yet.
        #[arg(long, requires = "whole_project")]
        new_project: bool,
        /// The earlier decision that no longer holds.
        #[arg(long, value_name = "DECISION")]
        changes: Option<String>,
        /// Your own earlier note that this one puts right.
        #[arg(long, value_name = "DECISION")]
        corrects: Option<String>,
        /// The Start new text's event id, where the words are quoted from it.
        #[arg(long)]
        re: Option<String>,
        /// The person said it holds from now on, not for one case: it stands open under "What
        /// you told your leads". Without it the note is under "All notes". In doubt leave it out.
        /// Once given it stays with the note and with what corrects or changes it; only the
        /// person takes it away, with "That is wrong".
        #[arg(long)]
        from_now_on: bool,
    },
    /// Write down a goal: a lead, the coordinator or the person.
    ///
    /// Without --project: the project of your open work, else of this folder's repository. The
    /// coordinator writes a goal for a lead, so only a connected repository's folder says it.
    Add {
        name: String,
        /// What should be true, in one or two sentences (at most 500 characters).
        text: String,
        /// How we will know it (at most 500 characters).
        #[arg(long)]
        known: Option<String>,
        /// For work that was open already: the person accepts it or not. The coordinator only.
        #[arg(long)]
        proposed: bool,
        /// The Start new text's event id, where the goal's words and --known are quoted from
        /// it: without it the goal waits for the person's yes.
        #[arg(long)]
        re: Option<String>,
        /// Take a typed --project that no connected repository, task or goal has yet.
        #[arg(long)]
        new_project: bool,
    },
    /// Give a goal to a lead.
    Give { goal: String, agent: String },
    /// Move a goal to another project: its lead or the coordinator.
    Move {
        goal: String,
        /// At most 100 characters.
        project: String,
        /// Take a project that no connected repository, task or goal has yet.
        #[arg(long)]
        new_project: bool,
    },
    /// Say you work to this version of the goal's words: its lead.
    Confirm { goal: String, version: u32 },
    /// Add a link to a goal, or with --remove take one away. Any agent.
    #[command(hide = !crate::writers::WRITERS_ON)]
    Link {
        goal: String,
        url: String,
        /// What it is (at most 100 characters).
        #[arg(long)]
        title: Option<String>,
        /// Where the work came from; without it the link is only related. Given again, a
        /// link takes this title and role.
        #[arg(long)]
        source: bool,
        /// Take the link away.
        #[arg(long, conflicts_with_all = ["title", "source"])]
        remove: bool,
    },
    /// Say a proposed goal is fit for the person's yes: the lead of its project, not its own.
    #[command(hide = !crate::writers::WRITERS_ON)]
    Check {
        goal: String,
        version: u32,
        /// What you saw (at most 500 characters).
        seen: Option<String>,
    },
    /// One line on where the goal stands: its lead.
    Said {
        goal: String,
        /// At most 300 characters.
        text: String,
    },
    /// New words for a goal, on the version you read. Where the words are the person's, this
    /// asks them; else its lead changes them.
    #[command(group = clap::ArgGroup::new("new").required(true).multiple(true))]
    Change {
        goal: String,
        version: u32,
        /// At most 500 characters.
        #[arg(long, group = "new")]
        text: Option<String>,
        /// How we will know it; empty takes it away (at most 500 characters).
        #[arg(long, group = "new")]
        known: Option<String>,
        /// At most 500 characters.
        #[arg(long)]
        why: String,
    },
    /// Ask the person whether the goal is reached: its lead, on the words it confirmed.
    Close {
        goal: String,
        version: u32,
        /// One thing that was reached; repeat for several (at most 10, each at most 200
        /// characters).
        #[arg(long, required = true)]
        reached: Vec<String>,
        /// What is left, if anything (at most 500 characters).
        #[arg(long)]
        left: Option<String>,
    },
    /// End a goal on the person's word, quoted as they wrote it: the coordinator.
    #[command(group = clap::ArgGroup::new("outcome").required(true))]
    End {
        goal: String,
        /// The goal is reached.
        #[arg(long, group = "outcome")]
        reached: bool,
        /// The goal is given up.
        #[arg(long, group = "outcome")]
        given_up: bool,
        /// Their words; `-` reads them from the standard input.
        #[arg(long)]
        said: String,
    },
    /// Answer new words you proposed, on the person's word, quoted as they wrote it after
    /// you proposed them: the coordinator.
    Answer {
        goal: String,
        /// The person keeps the words as they are.
        #[arg(long, required = true)]
        refused: bool,
        /// Their words; `-` reads them from the standard input.
        #[arg(long)]
        said: String,
    },
    /// Take back your proposal to close, or the new words you proposed.
    Return {
        goal: String,
        /// At most 500 characters.
        why: Option<String>,
    },
    /// Say the goal waits for something no agent is on: its lead.
    Wait {
        goal: String,
        /// At most 500 characters.
        what: String,
        /// `operator`, or a name in words (at most 100 characters).
        #[arg(long)]
        on: String,
        /// `owner/repo#n`: the wait ends with the pull request (at most 100 characters).
        #[arg(long)]
        pr: Option<String>,
    },
    /// The wait is over (`agent-fleet goals` shows each one's id).
    Waited { wait: String },
    /// The goal's interview from the log: each round with its answers, and each summary with what
    /// the person said of it.
    #[command(hide = !crate::writers::STAGES_ON)]
    Interview { goal: String },
    /// Ask the person a round of questions on a goal: its lead.
    #[command(hide = !crate::writers::STAGES_ON)]
    Ask {
        goal: String,
        /// JSON: {"round": 1, "questions": [{"q": 1, "title": .., "text": ..,
        /// "options": [..], "recommended": [..], "several": false, "facts": ..}]}
        #[arg(long)]
        file: std::path::PathBuf,
    },
    /// Write down an answer the person gave in your pane: the goal's lead.
    #[command(hide = !crate::writers::STAGES_ON)]
    #[command(group = clap::ArgGroup::new("answer").required(true).multiple(true))]
    Answered {
        goal: String,
        /// The question's number.
        #[arg(long)]
        q: u32,
        /// Their own words.
        #[arg(group = "answer")]
        words: Option<String>,
        /// An option they picked; repeat for several.
        #[arg(long, group = "answer")]
        picked: Vec<String>,
        /// They took your recommendation.
        #[arg(long, group = "answer", conflicts_with_all = ["words", "picked"])]
        recommended: bool,
    },
    /// What you understood, for the person's yes: the goal's lead. Each part at most 1000
    /// characters.
    #[command(hide = !crate::writers::STAGES_ON)]
    Summary {
        goal: String,
        /// What it means.
        #[arg(long)]
        means: String,
        /// How we know it is reached.
        #[arg(long)]
        reached_when: String,
        /// The form of the solution.
        #[arg(long)]
        form: String,
        #[arg(long)]
        not_wanted: String,
        #[arg(long)]
        risks: String,
    },
    /// Move an understood goal to a stage: its lead. A step back says why.
    #[command(hide = !crate::writers::STAGES_ON)]
    Stage {
        goal: String,
        /// design, architecture, breakdown or work.
        stage: String,
        #[arg(long)]
        why: Option<String>,
    },
    /// Pause a goal with stages: its lead or the coordinator. Nothing new starts; what runs
    /// goes on.
    #[command(hide = !crate::writers::STAGES_ON)]
    Pause {
        goal: String,
        #[arg(long)]
        why: String,
        /// What ends the pause.
        #[arg(long)]
        ends: String,
        /// When to remind of it (RFC 3339). It ends nothing by itself.
        #[arg(long)]
        until: Option<chrono::DateTime<chrono::Utc>>,
    },
    /// End a pause you made, or one a lead of the goal made where you lead it now.
    #[command(hide = !crate::writers::STAGES_ON)]
    Resume { goal: String },
    /// Start a goal without its interview, on the person's word: the coordinator.
    #[command(hide = !crate::writers::STAGES_ON)]
    Skip {
        goal: String,
        /// The person's words.
        #[arg(long)]
        said: String,
    },
    /// Put a goal before another one in the order work is offered by; with no other, last of the
    /// placed ones. The coordinator. What the person placed, only the person moves.
    Before {
        goal: String,
        before: Option<String>,
    },
}

#[derive(Subcommand)]
pub(crate) enum TaskCmd {
    /// Create a task if new and assign it. Refused (409) if someone holds it; never spooled.
    /// `--queued` only records it, with no owner, as work that waits its turn; `--after`
    /// records what it waits on (`dep add`), so the fleet can ring the root when the chain stalls.
    Add {
        task: String,
        /// What will be true, at most 60 characters. The rest belongs in the issue.
        #[arg(long)]
        title: Option<String>,
        #[arg(long)]
        url: Option<String>,
        /// Assignee [default: you].
        #[arg(long, conflicts_with = "queued")]
        to: Option<String>,
        #[arg(long)]
        lead: Option<String>,
        /// Record the task with no owner: planned work, not started.
        #[arg(long)]
        queued: bool,
        /// A task this one waits on; repeat for several.
        #[arg(long, value_name = "TASK")]
        after: Vec<String>,
        /// The goal the task is for [default: the one goal of your own open tasks].
        #[arg(long)]
        goal: Option<String>,
        /// The task belongs to no goal: none is inherited, and one that hangs on a goal is
        /// taken off it.
        #[arg(long, conflicts_with = "goal")]
        no_goal: bool,
        /// When it is due, ahead and with its zone: 2026-03-02T03:00Z. From then its owner is
        /// rung once a day while it stays open; with no owner, its lead.
        #[arg(long, value_name = "TIME")]
        due: Option<String>,
    },
    /// Say when an open task is due, or with --clear that it no longer is. Its owner, who made
    /// it, a lead above either or the coordinator; a person at a shell cannot yet.
    Due {
        task: String,
        /// Ahead and with its zone: 2026-03-02T03:00Z.
        #[arg(required_unless_present = "clear", conflicts_with = "clear")]
        when: Option<String>,
        #[arg(long)]
        clear: bool,
    },
    /// Take an open task off the goal it hangs on; it is not cancelled. Its owner, who made it,
    /// a lead above either, the coordinator or the person.
    OffGoal {
        task: String,
    },
    /// Put a task before another one of its goal in the order work is offered by; with no other,
    /// last of the placed ones. The coordinator. What the person placed, only the person moves.
    Before {
        task: String,
        before: Option<String>,
    },
    /// Add a link to a task, or with --remove take one away. Any agent.
    #[command(hide = !crate::writers::WRITERS_ON)]
    Link {
        task: String,
        url: String,
        /// What it is (at most 100 characters).
        #[arg(long)]
        title: Option<String>,
        /// Where the work came from; without it the link is only related. Given again, a
        /// link takes this title and role.
        #[arg(long)]
        source: bool,
        /// Take the link away.
        #[arg(long, conflicts_with_all = ["title", "source"])]
        remove: bool,
    },
    /// Finish a task: completed, or with --failed failed. Frees it for a new claim. While its
    /// issue stays open and no open pull request names it, say what is left with one of --all,
    /// --rest and --given-up, now or once the task has ended.
    Done {
        task: String,
        #[arg(long)]
        failed: bool,
        /// Nothing is left: closes the issue too, unless another open task or pull request
        /// names it.
        #[arg(long, conflicts_with_all = ["failed", "rest", "given_up"])]
        all: bool,
        /// Why no change of code belongs to it (a trial, a question).
        #[arg(long, value_name = "WHY", requires = "all",
            conflicts_with_all = ["failed", "rest", "given_up"])]
        no_code: Option<String>,
        /// What is left: it becomes a task of its own on the same issue, with no owner. Say
        /// when with --due or --after.
        #[arg(long, value_name = "WHAT", conflicts_with_all = ["failed", "given_up"])]
        rest: Option<String>,
        /// When the rest is due, ahead and with its zone: 2026-03-02T03:00Z.
        #[arg(long, value_name = "TIME", requires = "rest",
            conflicts_with_all = ["failed", "all", "no_code", "given_up"])]
        due: Option<String>,
        /// A task the rest waits on; repeat for several.
        #[arg(long, value_name = "TASK", requires = "rest",
            conflicts_with_all = ["failed", "all", "no_code", "given_up"])]
        after: Vec<String>,
        /// It will not be done: closes the issue as not planned. The task's lead or the
        /// coordinator. The reason stays in the fleet, not on the issue.
        #[arg(long, value_name = "WHY", conflicts_with = "failed")]
        given_up: Option<String>,
    },
    /// Cancel a task, with --release only give it up, or with --orphaned cancel every open
    /// task whose owner is gone or which is ownerless past submitted.
    Rm {
        #[arg(required_unless_present = "orphaned", conflicts_with = "orphaned")]
        task: Option<String>,
        #[arg(long)]
        release: bool,
        #[arg(long, conflicts_with = "release")]
        orphaned: bool,
    },
    Ls {
        /// Include completed, failed and canceled tasks.
        #[arg(long)]
        all: bool,
    },
    Show {
        task: String,
    },
    /// Change a task's slug, its title, or both. Its state, history, blockers, asks and owner
    /// stay with it, and the old slug still names it. An owned task is its owner's, the owner's
    /// lead chain's or the root coordinator's to rename.
    Rename {
        /// The task: its slug, `<project>/<slug>` or `task:<project>/<slug>`.
        task: String,
        /// The new slug, in the same project: no `/`, `:` or spaces.
        #[arg(required_unless_present = "title")]
        new_slug: Option<String>,
        /// The new title: what will be true, at most 60 characters.
        #[arg(long)]
        title: Option<String>,
    },
}

#[derive(Subcommand)]
pub(crate) enum SaidCmd {
    /// The records, oldest first, the newest 500 of them.
    Ls {
        /// Only this agent's pane: a full `agent:` id.
        #[arg(long)]
        agent: Option<String>,
        /// Only this day, in UTC: 2026-01-31.
        #[arg(long)]
        day: Option<chrono::NaiveDate>,
    },
    /// Delete the text of what is named, for good; the record that something was said stays. A
    /// backup of the hub's log made before still has it.
    #[command(group = clap::ArgGroup::new("what").required(true).multiple(false))]
    Forget {
        /// One record, as `said ls` names it.
        #[arg(group = "what")]
        id: Option<String>,
        /// Everything of this day, in UTC: 2026-01-31.
        #[arg(long, group = "what")]
        day: Option<chrono::NaiveDate>,
        /// Everything of this agent's pane: a full `agent:` id.
        #[arg(long, group = "what")]
        agent: Option<String>,
    },
}

#[derive(Subcommand)]
pub(crate) enum AskCmd {
    /// The open asks: id, age, task, asker and the head of each question.
    Ls,
    /// One question for reading: who asks, the choices, the recommendation, the context, and
    /// its answer once it has one. Changes nothing and marks nothing as read. Exit code 1 for
    /// an id the state does not hold.
    Show {
        /// The `ask.raised` id, as `ask ls` prints it.
        ask: String,
        /// The same as JSON.
        #[arg(long)]
        json: bool,
    },
    /// Answer a question that is for you: an implementer's to its lead, or any such question as
    /// the root coordinator. The asker is told it is yours, not the operator's.
    Answer {
        ask: String,
        text: String,
        /// The row of who decides what by which you decided, with --why.
        #[arg(long, hide = !crate::writers::WRITERS_ON)]
        rule: Option<String>,
        /// One sentence: why that row applies here.
        #[arg(long, hide = !crate::writers::WRITERS_ON)]
        why: Option<String>,
    },
    /// Ask the person to let you retire an agent: a card with `yes` and `no` that serves one
    /// `retire <agent> --card <id>`. Prefer closing the agent's task: the cleanup takes it.
    Retire {
        /// The agent: a name or full id.
        agent: String,
        /// Why it has to go by hand.
        why: String,
    },
    /// Say whether an answer is a decision, or only a question or a comment: the asker, a lead
    /// above it or the coordinator, until the operator has said. <ask> is the `ask.raised` id.
    #[command(group = clap::ArgGroup::new("as").required(true))]
    Mark {
        ask: String,
        /// It is only a question or a comment: it leaves the decisions.
        #[arg(long, group = "as")]
        comment: bool,
        /// It is a decision.
        #[arg(long, group = "as")]
        decision: bool,
    },
    /// Every question in the log, open or not, with its answer, the operator's tick and the time
    /// to answer, and sums per rule and per asker (#1741). Questions between agents too.
    Log {
        /// Only those asked in this window: `24h`, `7d`. Default: the whole log.
        #[arg(long, value_parser = parse_window)]
        since: Option<i64>,
        /// Every field, as JSON.
        #[arg(long)]
        json: bool,
        /// Judgements to count beside the ticks, never as ticks: a JSON array of
        /// {"id", "rule", "avoidable", "reason", "by"}; avoidable: true, false or "unclear".
        #[arg(long)]
        guesses: Option<PathBuf>,
    },
    /// Withdraw an open ask that went stale, without answering it — it decides nothing, so
    /// the asker, an agent on its lead chain or the root coordinator may; the hub refuses
    /// anyone else and an ask already answered or withdrawn. <ask> is the `ask.raised` id,
    /// or a task with exactly one open ask.
    Withdraw {
        ask: String,
        /// Why the ask no longer needs an answer.
        #[arg(long)]
        reason: String,
        /// What the operator answered in chat, when that is why. It is kept in the record and
        /// decides nothing by itself. `-` reads it from the standard input.
        #[arg(long)]
        answer: Option<String>,
        /// The person said that answer holds from now on, not for this one card. In doubt leave
        /// it out.
        #[arg(long, requires = "answer")]
        from_now_on: bool,
    },
}

#[derive(Subcommand)]
pub(crate) enum WorktreeCmd {
    /// Record a worktree with no owner as yours: accepted only when your own session's
    /// transcript shows the command that made it. Run it in your agent's herdr pane.
    Claim {
        /// The worktree.
        path: PathBuf,
    },
}

#[derive(Subcommand)]
pub(crate) enum HookCmd {
    /// PreToolUse hook for Claude Code, Codex and Devin CLI: reads the tool call on stdin and refuses
    /// (exit 2) a shell command that runs a raw kill, pkill or killall, starts an agent outside
    /// herdr, or types into another agent's herdr pane (use `agent-fleet tell`).
    Bash {
        /// The call is Grok Build's: one whose tool or command this does not recognise is
        /// refused, not passed.
        #[arg(long, group = "payload")]
        grok: bool,
        /// The call is Antigravity's: a refusal is JSON on stdout with exit 0, and a call that
        /// passes prints nothing.
        #[arg(long, group = "payload")]
        agy: bool,
    },
    /// Claude Code status-line command: records the `rate_limits` it is fed for the host to
    /// publish as `agent.quota`, then runs an optional wrapped command on the same stdin and
    /// passes its stdout through. Always exits 0.
    Statusline {
        /// Print the fleet's own short line (context used, the 5 hour and week limits) when
        /// there is no command, or it fails or takes over 5 s. A spawned claude runs with it.
        #[arg(long)]
        line: bool,
        /// The status line to wrap, as `-- <cmd> <args>…`.
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        cmd: Vec<String>,
    },
    /// Harness hook (Claude Code `StopFailure`/`Notification`/`PreCompact`/`Stop`/
    /// `UserPromptSubmit`, and any harness whose payload matches): maps the hook JSON on
    /// stdin to an `agent.signal` event and writes it. Never fails; outside herdr it exits 0.
    Signal {
        /// Ignored: a hook exits 0 on any error, argument errors included.
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
    /// PostToolUse hook of the coordinator's chat, for `AskUserQuestion`: says so when the
    /// answer was a line of the fleet's and not the person's. Always exits 0.
    Answered {
        /// Ignored: a hook exits 0 on any error, argument errors included.
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
    /// PreToolUse hook of the coordinator's chat: allows a command of the fleet's that only
    /// looks, and says nothing of any other. Always exits 0.
    Look {
        /// Ignored: a hook exits 0 on any error, argument errors included.
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
    /// SessionStart hook of a spawned claude, after a compaction: names the file of its brief
    /// again. Says nothing where there is no such file. Always exits 0.
    Brief {
        /// The brief's file. A hook exits 0 on any error, argument errors included.
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
    /// PostToolUse hook for Claude Code and Devin CLI: hands the agent the tells its host left in
    /// its pane's mailbox while it was busy (`additionalContext`). Always exits 0.
    Mail {
        /// Ignored: a hook exits 0 on any error, argument errors included.
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
    /// PostToolUse hook for Claude Code: when the agent has unread tells, prints them, so a tell sent during a
    /// long turn arrives at the next tool call. It marks them read once the session's transcript
    /// shows their text, and prints again what the harness dropped or cut. Silent with none. Always exits 0.
    Unread {
        /// Ignored: a hook exits 0 on any error, argument errors included.
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
}

#[derive(Subcommand)]
pub(crate) enum ResourceCmd {
    /// At most --max worktrees hold any of <resources> at once; `doctor` flags a breach.
    Limit {
        name: String,
        #[arg(required = true)]
        resources: Vec<String>,
        #[arg(long, default_value_t = 1)]
        max: u32,
        /// Expiry: `HH:MM` today, local time, or an RFC 3339 timestamp.
        #[arg(long, value_parser = parse_until)]
        until: Option<DateTime<Utc>>,
        /// [default: this machine]
        #[arg(long)]
        host: Option<String>,
    },
    /// Remove a rule.
    Unlimit {
        name: String,
        #[arg(long)]
        host: Option<String>,
    },
}

fn parse_until(s: &str) -> Result<DateTime<Utc>, String> {
    if let Ok(t) = DateTime::parse_from_rfc3339(s) {
        return Ok(t.with_timezone(&Utc));
    }
    let t = chrono::NaiveTime::parse_from_str(s, "%H:%M")
        .map_err(|_| format!("not HH:MM or RFC 3339: {s}"))?;
    chrono::Local::now()
        .date_naive()
        .and_time(t)
        .and_local_timezone(chrono::Local)
        .earliest()
        .map(|t| t.with_timezone(&Utc))
        .ok_or_else(|| format!("{s} does not exist today"))
}

fn parse_level(s: &str) -> Result<Level, String> {
    serde_json::from_value(json!(s)).map_err(|_| {
        format!(
            "not a level: {s} (root-coordinator, domain-lead, implementation-lead, implementer)"
        )
    })
}

/// `owner/repo#n`, as an ask's card links it.
fn parse_reference(s: &str) -> Result<String, String> {
    match crate::state::pr_of(s, "") {
        Some((slug, n)) if [format!("{slug}#{n}"), format!("{slug}#pr{n}")].contains(&s.into()) => {
            Ok(s.to_string())
        }
        _ => Err(format!("not <owner/repo>#<number>: {s}")),
    }
}

/// `owner/repo#n@<sha>`: the pull request as written, and the merge. Whether the sha is a full
/// head is the hub's to say.
fn parse_head(s: &str) -> Result<(String, MergeAsked), String> {
    let form = || format!("not <owner/repo>#<number>@<full sha>: {s}");
    let (name, head) = s.rsplit_once('@').ok_or_else(form)?;
    let name = parse_reference(name).map_err(|_| form())?;
    let (repo, pr) = crate::state::pr_of(&name, "").ok_or_else(form)?;
    let head = head.to_string();
    Ok((name, MergeAsked { repo, pr, head }))
}

fn parse_lock(s: &str) -> Result<(String, PathBuf), String> {
    match s.split_once('=') {
        Some((name, dir)) if !name.is_empty() && !dir.is_empty() => {
            Ok((name.to_string(), PathBuf::from(dir)))
        }
        _ => Err(format!("not <name>=<dir>: {s}")),
    }
}

/// `owner/repo` exactly: one slash, two non-empty parts, not a path.
fn is_repo_slug(s: &str) -> bool {
    !s.starts_with('/') && s.split('/').count() == 2 && s.split('/').all(|p| !p.is_empty())
}

/// `<owner/repo>=<checkout>` (watched and spawnable) or a bare `<dir>` (watched only). An `=`
/// whose left side is not `owner/repo` is part of the path.
fn parse_repo(s: &str) -> Result<(Option<String>, PathBuf), String> {
    match s.split_once('=') {
        Some((slug, dir)) if is_repo_slug(slug) && !dir.is_empty() => {
            Ok((Some(slug.to_string()), PathBuf::from(dir)))
        }
        _ if !s.is_empty() => Ok((None, PathBuf::from(s))),
        _ => Err(format!("not <owner/repo>=<dir> or <dir>: {s}")),
    }
}

fn parse_set(s: &str) -> Result<(String, String), String> {
    let Some((k, v)) = s.split_once('=') else {
        return Err(format!("not KEY=VALUE: {s}"));
    };
    if k.is_empty()
        || !k
            .chars()
            .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_')
    {
        return Err(format!("brief keys are A-Z, 0-9 and _: {k}"));
    }
    Ok((k.to_string(), v.to_string()))
}

#[derive(Subcommand)]
pub(crate) enum DepCmd {
    Add { task: String, on: String },
    Rm { task: String, on: String },
}

/// The derived parser lists every command in one function, whose frame in a debug build was 1.6 MiB
/// when this was written: with the test's own, more than a test thread's 2 MiB. The program parses
/// on its main thread, with 8. So a test parses on a thread of that size: in a test build these two
/// stand before clap's in every `Cli::…` call.
#[cfg(test)]
impl Cli {
    pub(crate) fn try_parse_from<I, T>(args: I) -> Result<Self, clap::Error>
    where
        I: IntoIterator<Item = T>,
        T: Into<std::ffi::OsString> + Clone,
    {
        let args: Vec<std::ffi::OsString> = args.into_iter().map(Into::into).collect();
        on_a_main_stack(|| <Self as Parser>::try_parse_from(args))
    }

    pub(crate) fn command() -> clap::Command {
        on_a_main_stack(<Self as clap::CommandFactory>::command)
    }
}

#[cfg(test)]
fn on_a_main_stack<T: Send>(parse: impl FnOnce() -> T + Send) -> T {
    std::thread::scope(|scope| {
        let thread = std::thread::Builder::new().stack_size(8 << 20);
        let parsed = thread.spawn_scoped(scope, parse).expect("a thread");
        parsed.join().expect("the parse")
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const START: &str = include_str!("../docs/START.md");
    const USE: &str = include_str!("../docs/USE.md");

    /// The cells of START.md's table of programs, a row each, without the head.
    fn program_rows() -> Vec<Vec<&'static str>> {
        START
            .lines()
            .skip_while(|l| !l.starts_with("| Program |"))
            .skip(2)
            .take_while(|l| l.starts_with('|'))
            .map(|l| l.trim_matches('|').split('|').map(str::trim).collect())
            .collect()
    }

    /// The program's name in `fleet.toml`, which the first cell gives in brackets.
    fn kind_of(row: &[&'static str]) -> Option<&'static str> {
        Some(row[0].split_once("(`")?.1.trim_end_matches("`)"))
    }

    #[test]
    fn the_start_page_names_the_programs_the_code_knows() {
        let rows = program_rows();
        let mut kinds: Vec<&str> = rows.iter().filter_map(|r| kind_of(r)).collect();
        let mut known = crate::program::offered();
        kinds.sort();
        known.sort();
        assert_eq!(
            kinds, known,
            "docs/START.md's table and program::offered() differ"
        );
        let d = tempfile::tempdir().unwrap();
        for row in &rows {
            assert_eq!(row.len(), 6, "{row:?}");
            let (worker, coordinator) = (row[2], row[3]);
            let Some(kind) = kind_of(row) else {
                assert!(
                    !worker.starts_with("yes") && !coordinator.starts_with("yes"),
                    "{row:?}"
                );
                continue;
            };
            // Cursor's row is open until it is decided which of its two programs the fleet takes.
            if kind == "cursor" {
                continue;
            }
            assert!(worker.starts_with("yes"), "{row:?}");
            let runs = setup::coordinator_argv(kind, d.path(), "P".into(), None, d.path()).is_ok();
            assert_eq!(coordinator.starts_with("yes"), runs, "{row:?}");
        }
    }

    /// Every `agent-fleet ...` on a page, with a word for each `<placeholder>`.
    fn commands_on(page: &str) -> Vec<Vec<String>> {
        let mut found = Vec::new();
        let mut in_code = false;
        for line in page.lines() {
            if line.starts_with("```") {
                in_code = !in_code;
                continue;
            }
            let spans: Vec<&str> = if !in_code {
                line.split('`').skip(1).step_by(2).collect()
            } else if line.starts_with("agent-fleet ") {
                // What it is piped into is not ours to parse.
                line.split(" | ").take(1).collect()
            } else {
                line.split('"').skip(1).step_by(2).collect()
            };
            for span in spans.iter().filter(|s| s.starts_with("agent-fleet ")) {
                let mut words = Vec::new();
                for (i, part) in span.split('"').enumerate() {
                    if i % 2 == 1 {
                        words.push(part.to_string());
                        continue;
                    }
                    // `<a b>` becomes `1`, which is a name and a number.
                    let mut plain = String::new();
                    let mut depth = 0;
                    for c in part.chars() {
                        match c {
                            '<' => {
                                depth += 1;
                                plain.push('1');
                            }
                            '>' => depth -= 1,
                            _ if depth == 0 => plain.push(c),
                            _ => {}
                        }
                    }
                    words.extend(plain.split_whitespace().map(str::to_string));
                }
                found.push(words);
            }
        }
        found
    }

    #[test]
    fn a_thread_too_small_for_the_parser_parses_all_the_same() {
        let small = std::thread::Builder::new().stack_size(512 << 10);
        let parsed = small.spawn(|| Cli::try_parse_from(["agent-fleet", "ps"]).is_ok());
        assert!(parsed.unwrap().join().unwrap());
    }

    /// Fails on a command that this command line does not accept.
    fn accepted(commands: Vec<Vec<String>>) {
        use clap::error::ErrorKind;
        for words in commands {
            let Err(e) = Cli::command().try_get_matches_from(&words) else {
                continue;
            };
            // The page may name a command without its arguments.
            let named_only = matches!(
                e.kind(),
                ErrorKind::MissingRequiredArgument
                    | ErrorKind::MissingSubcommand
                    | ErrorKind::DisplayHelpOnMissingArgumentOrSubcommand
                    | ErrorKind::DisplayVersion
            );
            assert!(named_only, "{words:?}: {e}");
        }
    }

    #[test]
    fn each_command_on_the_start_and_use_pages_exists() {
        let (start, used) = (commands_on(START), commands_on(USE));
        assert!(start.len() > 15, "{start:?}");
        assert!(used.len() > 12, "{used:?}");
        accepted(start.into_iter().chain(used).collect());
    }

    /// #2192: `setup --chat-skill` writes the skill and nothing else, so no other flag of setup
    /// but `--remove` goes with it, where it would be dropped unsaid.
    #[test]
    fn chat_skill_takes_no_flag_of_setup_but_remove() {
        let cli = Cli::command();
        let setup = cli.find_subcommand("setup").expect("setup");
        let parsed = |more: &[String]| {
            let line = ["agent-fleet", "setup", "--chat-skill"].map(String::from);
            Cli::try_parse_from(line.iter().chain(more))
        };
        assert!(parsed(&["--remove".into()]).is_ok());
        for arg in setup.get_arguments() {
            let Some(flag) = arg.get_long() else { continue };
            if ["chat-skill", "remove"].contains(&flag) {
                continue;
            }
            let mut more = vec![format!("--{flag}")];
            if arg.get_action().takes_values() {
                let values = arg.get_possible_values();
                more.push(values.first().map_or("1", |v| v.get_name()).to_string());
            }
            let refused = parsed(&more).err().map(|e| e.kind());
            assert_eq!(
                refused,
                Some(clap::error::ErrorKind::ArgumentConflict),
                "--{flag}"
            );
        }
    }

    #[test]
    fn each_command_and_flag_of_the_setup_guide_exists() {
        let guide = cli::onboard::GUIDE;
        let commands = commands_on(guide);
        // A command written where `commands_on` does not look would go unchecked.
        let written = guide.matches("agent-fleet ").count();
        assert_eq!(commands.len(), written, "{commands:?}");
        accepted(commands);
        let cli = Cli::command();
        let setup = cli.find_subcommand("setup").expect("setup");
        let flags: Vec<String> = setup
            .get_arguments()
            .filter_map(|a| Some(format!("--{}", a.get_long()?)))
            .collect();
        // A hidden flag is not offered yet; once it shows, the guide has to name it.
        let hidden: Vec<String> = setup
            .get_arguments()
            .filter(|a| a.is_hide_set())
            .filter_map(|a| Some(format!("--{}", a.get_long()?)))
            .collect();
        // The guide names a flag on its own too: each is one of setup's or of every command, and
        // none of setup's is left out.
        for span in guide.split('`').filter(|s| s.starts_with("--")) {
            let flag = span.split(' ').next().unwrap_or(span);
            let global = cli.get_arguments().any(|a| {
                a.is_global_set() && a.get_long().is_some_and(|l| flag == format!("--{l}"))
            });
            let known = global || flags.iter().any(|f| f == flag);
            assert!(known, "{flag} is no flag of setup");
        }
        // On trial (#2192): setting up does not offer it, so the guide says nothing of it.
        for flag in flags
            .iter()
            .filter(|f| *f != "--chat-skill" && !hidden.contains(f))
        {
            assert!(guide.contains(flag.as_str()), "the guide leaves out {flag}");
        }
    }

    /// The `requires` that clap drops in some form of its command and that stay so: command,
    /// flag, what it requires. None promises to change or to reach less: without what it
    /// requires, the flag is a detail of an action the line does not ask for.
    const DROPPED_REQUIRES: &[(&str, &str, &str)] = &[
        ("assess", "kind", "correct"),
        ("assess", "truth", "score"),
        ("doctor", "why", "left_out"),
        ("found", "card", "take"),
        ("found", "chat", "propose"),
        ("found", "lead", "take"),
        ("found", "name", "take"),
        ("found", "profile", "take"),
        ("found", "repo", "take"),
        ("found", "started", "take"),
        ("rules", "all", "undo"),
        ("rules", "leave_out", "take"),
        ("rules", "new", "show"),
        ("rules", "repo", "show"),
        ("setup", "again", "test"),
        ("stats", "digest_sec", "wakes"),
        ("stats", "parts", "tokens"),
    ];

    /// The names in quotes in a list of clap's `Debug`, the only way it shows `requires`.
    fn quoted(list: &str) -> Vec<String> {
        list.split('"')
            .skip(1)
            .step_by(2)
            .map(String::from)
            .collect()
    }

    fn debug_list<'a>(debug: &'a str, field: &str) -> &'a str {
        let (_, rest) = debug
            .split_once(&format!(", {field}: ["))
            .unwrap_or_else(|| panic!("clap's Debug has no {field}: {debug}"));
        rest.split_once(']').unwrap().0
    }

    /// clap forgets a `requires` whose argument conflicts with one that is given (#2906), so the
    /// flag is taken without it and may then be read by nobody. Each such (flag, required).
    fn dropped_requires(cmd: &clap::Command, path: &str, out: &mut Vec<[String; 3]>) {
        let args: Vec<&clap::Arg> = cmd.get_arguments().collect();
        // (id, members, conflicts, more than one member at once)
        let groups: Vec<(String, Vec<String>, Vec<String>, bool)> = cmd
            .get_groups()
            .map(|g| {
                let debug = format!("{g:?}");
                assert!(
                    debug_list(&debug, "requires").is_empty(),
                    "walk it: {debug}"
                );
                (
                    g.get_id().to_string(),
                    g.get_args().map(|a| a.to_string()).collect(),
                    quoted(debug_list(&debug, "conflicts")),
                    debug.contains("multiple: true"),
                )
            })
            .collect();
        let groups_of = |id: &str| {
            let of = groups.iter().filter(|g| g.1.iter().any(|m| m == id));
            of.collect::<Vec<_>>()
        };
        let declared = |id: &str| -> Vec<String> {
            let Some(arg) = args.iter().find(|a| a.get_id() == id) else {
                return Vec::new();
            };
            let debug = format!("{arg:?}");
            let mut all = quoted(debug_list(&debug, "conflicts"));
            all.extend(quoted(debug_list(&debug, "overrides")));
            for (_, members, conflicts, multiple) in groups_of(id) {
                all.extend(conflicts.clone());
                if !multiple {
                    all.extend(members.iter().filter(|m| *m != id).cloned());
                }
            }
            all
        };
        let names = |id: &str, other: &str| {
            let said = declared(id);
            said.iter().any(|s| s == other) || groups_of(other).iter().any(|g| said.contains(&g.0))
        };
        let conflict = |a: &str, b: &str| names(a, b) || names(b, a);
        for flag in &args {
            let id = flag.get_id().as_str();
            let debug = format!("{flag:?}");
            let requires = debug_list(&debug, "requires").split("), ");
            for needed in requires.filter_map(|one| quoted(one).pop()) {
                let dropped = args.iter().map(|a| a.get_id().as_str()).any(|given| {
                    given != id
                        && given != needed
                        && conflict(&needed, given)
                        && !conflict(id, given)
                });
                if dropped {
                    out.push([path.trim().to_string(), id.to_string(), needed]);
                }
            }
        }
        for sub in cmd.get_subcommands() {
            dropped_requires(sub, &format!("{path} {}", sub.get_name()), out);
        }
    }

    #[test]
    fn no_new_requires_is_one_that_clap_drops() {
        let mut cli = Cli::command();
        cli.build();
        let mut found = Vec::new();
        dropped_requires(&cli, "", &mut found);
        found.sort();
        let kept: Vec<[String; 3]> = DROPPED_REQUIRES
            .iter()
            .map(|(c, f, r)| [*c, *f, *r].map(String::from))
            .collect();
        assert_eq!(
            found, kept,
            "a flag here is taken without what it requires: give it `conflicts_with` of what \
             conflicts with that, or list it in DROPPED_REQUIRES if it promises nothing"
        );
    }

    /// The pairs the walk cannot see go unmended: each form that was taken is refused.
    #[test]
    fn a_flag_that_narrows_is_not_taken_without_what_it_requires() {
        for line in [
            "retire --worktree /w --host h --decide keep",
            "retire nm --host h",
            "retire nm --give-up",
            "retire nm --pane-only --give-up",
            "stats --log --from 2026-01-01T00:00:00Z",
            "stats --tokens --to 2026-01-01T00:00:00Z",
            "repo add /co --no-forge --url u",
            "repo add /co --no-forge --required-job j",
            "task done t --all --due 2026-03-02T03:00Z",
            "task done t --given-up w --after t2",
            "task done t --failed --no-code w",
            "task done t --failed --all",
        ] {
            let words = std::iter::once("agent-fleet").chain(line.split(' '));
            assert!(Cli::try_parse_from(words).is_err(), "{line}");
        }
    }

    #[test]
    fn a_repo_arg_with_an_equals_inside_a_path_stays_a_path() {
        assert_eq!(
            parse_repo("o/r=/co/dir").unwrap(),
            (Some("o/r".into()), PathBuf::from("/co/dir"))
        );
        assert_eq!(
            parse_repo("/plain/dir").unwrap(),
            (None, PathBuf::from("/plain/dir"))
        );
        // `foo=2` is a path containing '=', not a slug: `foo` has no slash.
        assert_eq!(parse_repo("foo=2").unwrap(), (None, PathBuf::from("foo=2")));
        // `/p=2`: the left side starts with '/', so it is a path.
        assert_eq!(parse_repo("/p=2").unwrap(), (None, PathBuf::from("/p=2")));
    }

    #[test]
    fn tell_force_parses_before_the_text_and_defaults_off() {
        let f = |a: &[&str]| match Cli::try_parse_from(a).unwrap().cmd {
            Cmd::Tell { force, text, .. } => (force, text),
            _ => panic!("not a tell"),
        };
        let (force, text) = f(&[
            "agent-fleet",
            "tell",
            "--force",
            "lead",
            "DONE",
            "r",
            "all",
            "done",
        ]);
        assert!(force && text == ["all", "done"]);
        assert!(!f(&["agent-fleet", "tell", "lead", "DONE", "r", "t"]).0);
    }

    #[test]
    fn coordinator_rotate_is_a_subcommand_and_a_program_still_parses() {
        let f = |a: &[&str]| match Cli::try_parse_from(a).unwrap().cmd {
            Cmd::Coordinator { cmd, program, .. } => (cmd, program),
            _ => panic!("not coordinator"),
        };
        let (cmd, program) = f(&["agent-fleet", "coordinator", "rotate"]);
        assert!(matches!(cmd, Some(CoordinatorCmd::Rotate { finish: None })) && program.is_none());
        let (cmd, program) = f(&["agent-fleet", "coordinator", "tick", "--dry-run"]);
        assert!(
            matches!(
                cmd,
                Some(CoordinatorCmd::Tick {
                    dry_run: true,
                    baseline: false
                })
            ) && program.is_none()
        );
        let (cmd, program) = f(&["agent-fleet", "coordinator", "claude", "--pane", "p1"]);
        assert!(cmd.is_none() && program.as_deref() == Some("claude"));
        assert!(f(&["agent-fleet", "coordinator"]).0.is_none());
    }

    #[test]
    fn dev_clean_has_no_execute_flag() {
        assert!(Cli::try_parse_from(["agent-fleet", "dev", "clean"]).is_ok());
        for flag in ["--execute", "--yes", "--dry-run"] {
            assert!(Cli::try_parse_from(["agent-fleet", "dev", "clean", flag]).is_err());
        }
    }

    #[test]
    fn ask_keeps_its_raise_shape_and_gains_ls_and_withdraw() {
        // `ask <task> <question>` still raises; `ls` and `withdraw` are subcommands.
        let raised = Cli::try_parse_from([
            "agent-fleet",
            "ask",
            "task:p/1",
            "which one?",
            "--option",
            "a",
        ])
        .unwrap();
        match raised.cmd {
            Cmd::Ask {
                cmd: None,
                task,
                question,
                options,
                ..
            } => {
                assert_eq!(task.as_deref(), Some("task:p/1"));
                assert_eq!(question.as_deref(), Some("which one?"));
                assert_eq!(options, ["a"]);
            }
            _ => panic!("not a raise"),
        }
        assert!(matches!(
            Cli::try_parse_from(["agent-fleet", "ask", "ls"])
                .unwrap()
                .cmd,
            Cmd::Ask {
                cmd: Some(AskCmd::Ls),
                ..
            }
        ));
        match Cli::try_parse_from([
            "agent-fleet",
            "ask",
            "withdraw",
            "task:p/1",
            "--reason",
            "moot",
        ])
        .unwrap()
        .cmd
        {
            Cmd::Ask {
                cmd: Some(AskCmd::Withdraw { ask, reason, .. }),
                ..
            } => {
                assert_eq!(ask, "task:p/1");
                assert_eq!(reason, "moot");
            }
            _ => panic!("not ask withdraw"),
        }
        assert!(
            Cli::try_parse_from(["agent-fleet", "ask", "withdraw", "x"]).is_err(),
            "--reason is required"
        );
        let with_ref =
            |r: &str| Cli::try_parse_from(["agent-fleet", "ask", "task:p/1", "q", "--ref", r]);
        assert!(with_ref("o/r#7").is_ok());
        for bad in ["7", "r#7", "o/r#x", "o/r"] {
            assert!(with_ref(bad).is_err(), "{bad}");
        }
        let marked = |extra: &[&str]| {
            let args = ["agent-fleet", "ask", "task:p/1", "q"].iter().chain(extra);
            Cli::try_parse_from(args)
        };
        assert!(marked(&["--merge-yes", "Yes", "--head", "o/r#7@abc"]).is_ok());
        assert!(marked(&["--merge-yes", "Yes", "--head", "o/r#pr7@abc"]).is_ok());
        for bad in ["o/r#7", "7@abc", "r#7@abc", "o/r@abc", "abc"] {
            assert!(
                marked(&["--merge-yes", "Yes", "--head", bad]).is_err(),
                "{bad}"
            );
        }
        assert!(marked(&["--merge-yes", "Yes"]).is_err());
        assert!(marked(&["--head", "o/r#7@abc"]).is_err());
    }

    #[test]
    fn task_rm_orphaned_is_a_mode_not_a_single_task() {
        let orphaned = Cli::try_parse_from(["agent-fleet", "task", "rm", "--orphaned"]).unwrap();
        let Cmd::Task {
            cmd:
                TaskCmd::Rm {
                    task,
                    release,
                    orphaned,
                },
        } = orphaned.cmd
        else {
            panic!("not task rm")
        };
        assert!(orphaned && !release && task.is_none());
        assert!(
            Cli::try_parse_from(["agent-fleet", "task", "rm", "task:p/1", "--orphaned"]).is_err()
        );
        assert!(
            Cli::try_parse_from(["agent-fleet", "task", "rm", "--orphaned", "--release"]).is_err()
        );
        assert!(Cli::try_parse_from(["agent-fleet", "task", "rm"]).is_err());
    }

    #[test]
    fn hook_mail_eats_any_arguments() {
        assert!(Cli::try_parse_from(["agent-fleet", "hook", "mail", "--bogus", "x"]).is_ok());
    }

    #[test]
    fn spawn_expect_is_a_positive_duration() {
        let expect = |a: &[&str]| match Cli::try_parse_from(a).unwrap().cmd {
            Cmd::Spawn { expect, .. } => expect,
            _ => panic!("not spawn"),
        };
        assert_eq!(
            expect(&["agent-fleet", "spawn", "o/r#1", "--expect", "30m"]),
            Some(30 * 60)
        );
        assert!(Cli::try_parse_from(["agent-fleet", "spawn", "o/r#1", "--expect", "0m"]).is_err());
    }

    #[test]
    fn mcp_is_a_repeatable_name_and_never_for_all_agents() {
        let mcp = |args: &[&str]| match Cli::try_parse_from(args).map(|c| c.cmd) {
            Ok(Cmd::Spawn { mcp, .. } | Cmd::Restart { mcp, .. }) => Some(mcp),
            _ => None,
        };
        for cmd in [["spawn", "o/r#1"], ["restart", "a"]] {
            let with = |more: &[&str]| mcp(&[&["agent-fleet"][..], &cmd[..], more].concat());
            assert_eq!(with(&[]).unwrap(), Vec::<String>::new());
            assert_eq!(with(&["--mcp", "a", "--mcp", "b"]).unwrap(), ["a", "b"]);
            assert_eq!(with(&["--mcp", ""]), None);
        }
        assert_eq!(
            mcp(&["agent-fleet", "restart", "--all", "--mcp", "a"]),
            None
        );
    }

    #[test]
    fn stats_wakes_takes_a_hub_log_and_a_window() {
        let parse = |a: &[&str]| Cli::try_parse_from(a).map(|c| c.cmd);
        let Ok(Cmd::Stats {
            wakes: Some(db),
            from: Some(from),
            to: Some(to),
            digest_sec,
            ..
        }) = parse(&[
            "agent-fleet",
            "stats",
            "--wakes",
            "hub.db",
            "--from",
            "2026-12-16T20:37:00Z",
            "--to",
            "2026-12-16T22:51:00Z",
        ])
        else {
            panic!("not a wakes count");
        };
        assert_eq!(db, PathBuf::from("hub.db"));
        assert_eq!((to - from).num_minutes(), 134);
        assert_eq!(digest_sec, 300);
        assert!(
            parse(&["agent-fleet", "stats", "--wakes", "hub.db"]).is_err(),
            "a window is required"
        );
        assert!(parse(&["agent-fleet", "stats", "--from", "2026-12-16T20:37:00Z"]).is_err());
    }

    #[test]
    fn stats_defaults_to_the_scorecard_and_log_keeps_the_old_vitals() {
        let stats = |a: &[&str]| match Cli::try_parse_from(a).unwrap().cmd {
            Cmd::Stats {
                since,
                by,
                log,
                json,
                ..
            } => (since, by, log, json),
            _ => panic!("not stats"),
        };
        assert_eq!(
            stats(&["agent-fleet", "stats"]),
            (None, scorecard::By::Profile, false, false)
        );
        assert_eq!(
            stats(&["agent-fleet", "stats", "--log", "--since", "7d", "--json"]),
            (Some(7 * 86400), scorecard::By::Profile, true, true)
        );
        assert_eq!(
            stats(&["agent-fleet", "stats", "--by", "kind"]).1,
            scorecard::By::Kind
        );
        assert!(Cli::try_parse_from(["agent-fleet", "stats", "--by", "bogus"]).is_err());
        assert!(Cli::try_parse_from(["agent-fleet", "stats", "--disk", "--json"]).is_ok());
        assert!(Cli::try_parse_from(["agent-fleet", "stats", "--disk", "--since", "7d"]).is_err());
    }

    #[test]
    fn hook_unread_eats_any_arguments() {
        assert!(Cli::try_parse_from(["agent-fleet", "hook", "unread"]).is_ok());
        assert!(Cli::try_parse_from(["agent-fleet", "hook", "unread", "--bogus", "-f"]).is_ok());
    }

    #[test]
    fn hook_signal_eats_any_arguments() {
        // Exit 2 from a Stop or UserPromptSubmit hook blocks Claude Code — `hook signal`
        // parses whatever comes after `signal` and always exits 0.
        assert!(Cli::try_parse_from(["agent-fleet", "hook", "signal"]).is_ok());
        assert!(
            Cli::try_parse_from(["agent-fleet", "hook", "signal", "--bogus", "x", "-f"]).is_ok()
        );
    }
}

#[cfg(test)]
mod run_flags {
    #[test]
    fn an_unknown_flag_of_run_is_refused_and_the_commands_own_pass() {
        let parse = |line: &str| super::Cli::try_parse_from(line.split(' '));
        for ok in [
            "agent-fleet run --heavy -- cargo test --release",
            "agent-fleet run --heavy cargo test --release",
            "agent-fleet run --heavy --list",
        ] {
            assert!(parse(ok).is_ok(), "{ok}");
        }
        for refused in [
            "agent-fleet run --heavy --lsit",
            "agent-fleet run --heavy --verbose cargo test",
            "agent-fleet run --heavy --list cargo",
            "agent-fleet run --detach --list",
        ] {
            assert!(parse(refused).is_err(), "{refused}");
        }
    }
}
