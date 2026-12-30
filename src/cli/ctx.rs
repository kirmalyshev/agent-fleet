//! The context every command runs in: the parsed command line, the data directories, and the
//! hub client and fleet state reads and writes built on them.

pub(crate) use crate::agent_id::short;
use crate::client::{DEFAULT_INSTANCE, Refused};
use crate::cmdline::sh_quote;
use crate::*;
use reqwest::StatusCode;

/// How long a command waits for the state of a hub that took its connection.
const SLOW_HUB: std::time::Duration =
    std::time::Duration::from_secs(if cfg!(test) { 3 } else { 60 });
/// The pauses between the asks of a command that would else fold the replica.
const SLOW_HUB_PAUSES: [std::time::Duration; 2] = [
    std::time::Duration::from_secs(if cfg!(test) { 0 } else { 5 }),
    std::time::Duration::from_secs(if cfg!(test) { 0 } else { 15 }),
];

/// `Ctx::resolve_agent` in a `state` already read.
pub(crate) fn resolve_in(state: &Result<State>, name: &str) -> Result<String> {
    // A pane id (`w1:p2`) has a colon too; only `agent:` makes a full id.
    match (state, name.starts_with("agent:")) {
        (Ok(s), true) => Ok(s.current(name).to_string()),
        // With no hub to ask, the id as given: the hub rewrites a replaced one itself.
        (Err(_), true) => Ok(name.to_string()),
        (Ok(s), false) => up_named(s, name),
        (Err(e), false) => bail!("{e:#}"),
    }
}

impl tui::Fleet for Ctx {
    async fn snapshot(&self) -> Result<(State, Option<String>)> {
        // One ask: the screen is refreshed again anyway, and must not be written over.
        let got = self.client()?.state_within(SLOW_HUB).await;
        self.or_replica(got)
    }

    async fn flow(&self) -> Result<std::collections::BTreeMap<String, flow::ProjectFlow>> {
        Ok(serde_json::from_value(self.client()?.flow().await?)?)
    }

    async fn rules(&self, project: &str) -> Result<serde_json::Value> {
        self.client()?.rules(project).await
    }

    async fn task(&self, task: &str, body: Known, attempt: Option<String>) -> Result<String> {
        self.ownership_write(task, body, attempt).await
    }

    async fn tell(&self, agent: &str, text: &str) -> Result<String> {
        let body = MsgSent {
            to: agent.to_string(),
            kind: "NOTE".into(),
            reference: "tui".into(),
            text: text.to_string(),
            closes: Vec::new(),
            group: None,
            answer_by: None,
        };
        self.write(Envelope::new(
            self.me().await?,
            &self.cli.project,
            Known::MsgSent(body),
        ))
        .await
    }

    async fn answer(&self, ask: &str, text: &str, approve: bool) -> Result<String> {
        self.client()?.answer(ask, text, approve).await
    }

    fn open_page(&self, address: &str) -> Option<std::sync::mpsc::Receiver<bool>> {
        // An editor's Remote SSH sets `$BROWSER` to a helper that opens it on the person's side.
        let helper = std::env::var("BROWSER").is_ok_and(|b| !b.trim().is_empty());
        if !helper && !super::remote_board::screen_here() {
            return None;
        }
        let (tx, rx) = std::sync::mpsc::channel();
        let address = address.to_string();
        // Some openers end only with the browser.
        std::thread::spawn(move || tx.send(ui::open_in_browser(&address).is_ok()));
        Some(rx)
    }

    fn cli(&self) -> Vec<String> {
        // After a self-update the running binary's file is replaced: run the new one.
        let exe = crate::cmdline::this_exe().map_or_else(
            |_| "agent-fleet".to_string(),
            |p| p.to_string_lossy().into_owned(),
        );
        let mut v = vec![exe];
        v.extend(self.cli.passed_on());
        if let Some(me) = &self.cli.me {
            v.extend(["--as".into(), me.clone()]);
        }
        v
    }

    fn instance(&self) -> &str {
        &self.cli.instance
    }

    async fn hub(&self) -> String {
        match self.hub_in_use().await {
            Ok(hub) => hub,
            Err(_) => {
                let all = self.hubs().unwrap_or_default();
                all.split(',').next().unwrap_or_default().trim().into()
            }
        }
    }

    fn host(&self) -> String {
        self.host_name()
    }

    async fn other_states(&self) -> Result<Vec<(String, Result<State>)>> {
        // Under `--hub` or `--token-file` the dir's own hub is another one than the one read.
        let own = (self.cli.hub.is_none() && self.cli.token_file.is_none())
            .then(|| scan::real(&self.paths.dir.to_string_lossy()));
        other_instances(own).await
    }

    fn attribution(&self) -> Result<crate::sweep::Attribution> {
        attributions(&self.paths.dir)
    }

    fn checkouts(&self) -> Result<Vec<std::path::PathBuf>> {
        connected(&self.cli.instance)
    }

    fn never_had_fleet(&self) -> bool {
        let c = &self.cli;
        // Nothing names a hub, and no instance on this machine has a fleet's file.
        c.hub.is_none()
            && c.token_file.is_none()
            && c.me.is_none()
            && crate::hostseal::held().is_none()
            && Paths::instance_dirs().is_some_and(|all| {
                let mut dirs: Vec<std::path::PathBuf> =
                    all.into_iter().map(|(_, d)| d.into()).collect();
                dirs.push(self.paths.dir.clone());
                worktree::no_fleet_files(&dirs)
            })
    }
}

/// The terminal app over `fleets` (`tui::run`), alone on its screen: a line this process writes to
/// stderr meanwhile would scroll it away (#2982).
pub(crate) async fn screen(fleets: &[Ctx], on: usize) -> Result<()> {
    let _quiet = Quiet::new()?;
    tui::run(fleets, on).await
}

/// Stderr leads nowhere while this lives, if it is a terminal: one sent to a file still gets
/// every line. A panic is still shown.
struct Quiet(std::sync::Arc<std::os::fd::OwnedFd>);

impl Quiet {
    fn new() -> Result<Option<Self>> {
        use std::io::IsTerminal as _;
        let stderr = std::io::stderr();
        if !stderr.is_terminal() {
            return Ok(None);
        }
        let kept = std::sync::Arc::new(rustix::io::fcntl_dupfd_cloexec(&stderr, 3)?);
        let nowhere = std::fs::OpenOptions::new().write(true).open("/dev/null")?;
        let (before, back) = (std::panic::take_hook(), kept.clone());
        std::panic::set_hook(Box::new(move |info| {
            let _ = rustix::stdio::dup2_stderr(&back);
            before(info);
        }));
        rustix::stdio::dup2_stderr(&nowhere)?;
        Ok(Some(Self(kept)))
    }
}

impl Drop for Quiet {
    fn drop(&mut self) {
        let _ = rustix::stdio::dup2_stderr(&self.0);
    }
}

pub(crate) fn read_token(ctx: &Ctx) -> Result<String> {
    let file = ctx
        .cli
        .token_file
        .clone()
        .unwrap_or_else(|| ctx.paths.token());
    client::read_token(&file)
}

/// A one-time code that signs a browser in to `hub`'s board; `None` when the hub is older
/// than these codes. Every other failure says what is wrong and what to do, and no token.
pub(crate) async fn sign_in_code(
    hub: &str,
    token: &str,
    instance: &str,
    here: bool,
) -> Result<Option<String>> {
    // The client spools events only, and this is none.
    let client = Client::new(hub, token.to_string(), PathBuf::new());
    let e = match client.post_json("/ui/code", &json!({ "here": here })).await {
        Ok(answer) => {
            let code = answer["code"].as_str().context("the hub sent no code")?;
            return Ok(Some(code.into()));
        }
        Err(e) => e,
    };
    match e.downcast_ref::<Refused>().map(|r| r.status) {
        Some(StatusCode::NOT_FOUND) => Ok(None),
        Some(StatusCode::UNAUTHORIZED) => {
            bail!("the hub at {hub} refuses the token: this token file is not this hub's")
        }
        Some(StatusCode::FORBIDDEN) => bail!(
            "this token is a scoped one: only the operator's token can open the board signed in"
        ),
        Some(_) => Err(e.context(format!("the hub at {hub} gave no sign-in code"))),
        None => {
            let named = match instance {
                DEFAULT_INSTANCE => String::new(),
                name => format!("--instance {} ", sh_quote(name)),
            };
            Err(e.context(format!(
                "the hub at {hub} does not answer: run `agent-fleet {named}setup`, it starts \
                 what is down"
            )))
        }
    }
}

/// The address that signs a browser in to `hub`'s board. A one-time code rides in the URL
/// fragment, which the browser never sends to a server: the opener's arguments are visible to
/// every local user. A hub older than the codes gets the token there, as before (#2170).
pub(crate) async fn signed_in_address(hub: &str, token: &str, instance: &str) -> Result<String> {
    // For the browser here: the code is then this user's alone (#2209). Under WSL the browser
    // is Windows', whose connection the Linux side cannot name.
    let here = std::env::var_os("WSL_DISTRO_NAME").is_none();
    Ok(match sign_in_code(hub, token, instance, here).await? {
        Some(code) => format!("{hub}/#code={code}"),
        None => format!("{hub}/#token={token}"),
    })
}

/// Opens the hub's board in the default browser, signed in.
pub(crate) async fn open_board(hub: &str, token: &str, instance: &str) -> Result<()> {
    open_address(hub, &signed_in_address(hub, token, instance).await?)
}

/// Gives the browser `address`, one of `signed_in_address`'s for `hub`.
pub(crate) fn open_address(hub: &str, address: &str) -> Result<()> {
    match ui::open_in_browser(address) {
        Ok(()) => {
            println!("opened {hub}/ in the browser");
            Ok(())
        }
        Err(opener) => bail!(
            "could not run {opener}; open {hub}/ yourself and paste the token from the token file"
        ),
    }
}

pub(crate) fn host_name(cli: &Cli) -> String {
    cli.host_name.clone().unwrap_or_else(|| {
        rustix::system::uname()
            .nodename()
            .to_string_lossy()
            .into_owned()
    })
}

pub(crate) struct Ctx {
    pub(crate) cli: Cli,
    pub(crate) paths: Paths,
}

impl Ctx {
    pub(crate) fn host_name(&self) -> String {
        host_name(&self.cli)
    }

    /// The hub's address as it was given: one, or a list. Refused where this fleet has none:
    /// nothing meant for it goes to the default fleet's hub (#3016).
    pub(crate) fn hubs(&self) -> Result<String> {
        if let Some(hub) = self.cli.hub.clone() {
            return Ok(hub);
        }
        let name = &self.cli.instance;
        self.paths.hub_url(name).with_context(|| {
            let config = fleet_config::machine_dir(name);
            let known = match client::is_known(&self.paths.dir, config.as_deref()) {
                true => Ok(()),
                false => Err(Paths::base()
                    .map(|b| client::known_instances(&b, crate::tmpdir::config_base().as_deref()))
                    .unwrap_or_default()),
            };
            client::no_hub(name, known)
        })
    }

    /// The address a browser takes: of a list, the one that answers.
    pub(crate) async fn hub_in_use(&self) -> Result<String> {
        let hub = self.hubs()?;
        if !hub.contains(',') {
            return Ok(hub);
        }
        Ok(self.client()?.hub_url().await.to_string())
    }

    pub(crate) fn client(&self) -> Result<Client> {
        // Before the token: a fleet with no hub yet has none either.
        let hubs = self.hubs()?;
        let token_file = self
            .cli
            .token_file
            .clone()
            .unwrap_or_else(|| self.paths.token());
        // A sealed host's token is its own hub's: a token file named for this dir is read
        // instead (`other_instances`).
        let named = self.cli.token_file.as_ref() == Some(&self.paths.token());
        Ok(Client::keeping(
            &self.cli.hubs,
            &hubs,
            match crate::hostseal::held().filter(|_| !named) {
                Some(t) => t.to_string(),
                None => client::read_token(&token_file)?,
            },
            self.paths.spool(),
        ))
    }

    /// `task:<project>/<n>`; a bare name is put in the current project.
    pub(crate) fn task_id(&self, t: &str) -> String {
        if t.starts_with("task:") {
            t.to_string()
        } else {
            format!("task:{}/{t}", self.cli.project)
        }
    }

    pub(crate) fn project_of(&self, task: &str) -> String {
        task.strip_prefix("task:")
            .and_then(|t| t.split_once('/'))
            .map_or(self.cli.project.clone(), |(p, _)| p.to_string())
    }

    /// The agent whose session this one was moved from (#2619): the pane variables are then
    /// those of whoever started the daemon.
    fn moved_from(&self) -> Option<Actor> {
        let var = |k: &str| std::env::var(k).ok();
        let env = var("AGENT_FLEET_AGENT");
        // A typed `--as` stands.
        if self.cli.me.is_some() && self.cli.me != env {
            return None;
        }
        match crate::whose::whose(&var, Some(&self.paths.dir)) {
            crate::whose::Whose::Agent { id, .. } => Some(Actor {
                kind: ActorKind::Agent,
                id,
            }),
            _ => None,
        }
    }

    pub(crate) async fn me(&self) -> Result<Actor> {
        if let Some(agent) = self.moved_from() {
            return Ok(agent);
        }
        if let Some(id) = &self.cli.me {
            return Ok(Actor {
                kind: ActorKind::Agent,
                id: id.clone(),
            });
        }
        self.pane_agent().await
    }

    /// The agent of the chat this is the shell of (`mux::taken::chat_here`).
    fn chat_agent(&self) -> Option<Actor> {
        if crate::seat::marked() {
            return None;
        }
        let dir = &self.paths.dir;
        let crate::mux::taken::Shell::Chat(here) =
            crate::mux::taken::chat_here(dir, crate::seat::var)
        else {
            return None;
        };
        Some(Actor {
            kind: ActorKind::Agent,
            id: format!("agent:{}/{}/{}", self.host_name(), here.session, here.name),
        })
    }

    /// The agent this herdr pane holds, answered by herdr itself; in no pane, the chat's.
    async fn pane_agent(&self) -> Result<Actor> {
        if let (Ok("1"), Ok(pane), Ok(sock)) = (
            std::env::var("HERDR_ENV").as_deref(),
            std::env::var("HERDR_PANE_ID"),
            std::env::var("HERDR_SOCKET_PATH"),
        ) {
            let session = agent_id::session_here(|k| std::env::var(k).ok())
                .context("this pane names no herdr session")?;
            // The pane id stands in only for an agent herdr knows to be unnamed, as `agent-fleet host`
            // does; a failed lookup must not quietly give this agent a second identity.
            let got = mux::herdr_call(&mux::Mux::herdr(sock), "agent.get", json!({ "target": pane }))
                .await
                .map_err(|err| {
                    anyhow::anyhow!(
                        "could not ask herdr which agent this pane holds ({err:#}); pass --as or set AGENT_FLEET_AGENT"
                    )
                })?;
            let name = got["agent"]["name"].as_str().map_or(pane, str::to_string);
            return Ok(Actor {
                kind: ActorKind::Agent,
                id: format!("agent:{}/{session}/{name}", self.host_name()),
            });
        }
        if let Some(chat) = self.chat_agent() {
            return Ok(chat);
        }
        if crate::seat::marked() {
            bail!(
                "who is writing? {}; or pass --as agent:<host>/<session>/<name>",
                crate::seat::MARKED_SHELL
            );
        }
        bail!("who is writing? pass --as agent:<host>/<session>/<name> or set AGENT_FLEET_AGENT")
    }

    /// Who a PR evidence command writes as. The hub does not authenticate the writer per agent,
    /// so in a herdr pane it pins the pane's own agent — a `--as` or `AGENT_FLEET_AGENT`
    /// that disagrees is refused rather than let an agent write in another's name.
    pub(crate) async fn pane_pinned_me(&self) -> Result<Actor> {
        let in_pane = matches!(std::env::var("HERDR_ENV").as_deref(), Ok("1"))
            && std::env::var("HERDR_PANE_ID").is_ok()
            && std::env::var("HERDR_SOCKET_PATH").is_ok();
        if let Some(agent) = self.moved_from() {
            return Ok(agent);
        }
        if !in_pane && self.chat_agent().is_none() {
            return self.me().await;
        }
        let pane = self.pane_agent().await?;
        if let Some(id) = &self.cli.me
            && id != &pane.id
        {
            bail!("--as {id} disagrees with this pane's agent {}", pane.id);
        }
        Ok(pane)
    }

    /// The hub's state, or the local replica's when the hub is unreachable.
    pub(crate) async fn state(&self) -> Result<State> {
        let (s, note) = self.snapshot_state().await?;
        if let Some(note) = note {
            eprintln!("agent-fleet: {note}");
        }
        Ok(s)
    }

    /// The hub's state, or the local replica's with a note saying so when the hub is unreachable
    /// or hangs. A caller that writes or decides must not take a failed read for "no state".
    pub(crate) async fn snapshot_state(&self) -> Result<(State, Option<String>)> {
        let got = self.state_waiting().await;
        self.or_replica(got)
    }

    /// `got`, or the local replica's state when it says the hub is unreachable or hangs.
    fn or_replica(&self, got: Result<State>) -> Result<(State, Option<String>)> {
        let unreachable = |err: &anyhow::Error| {
            err.downcast_ref::<reqwest::Error>()
                .is_some_and(|e| e.is_connect() || e.is_timeout())
        };
        match got {
            Ok(s) => Ok((s, None)),
            // Only an unreachable hub falls back; a 401 or a 500 is a problem to see, not hide.
            Err(err) if unreachable(&err) && self.paths.replica().exists() => {
                self.replica_state(&err)
            }
            Err(err) => Err(err),
        }
    }

    /// `state`, for a command that only shows it, or refuses without it. A hub that took the
    /// connection is up: busy, or folding its log after a restart. Such a command then fails: a
    /// fold of the replica costs minutes of a core and slows that hub further (#1374).
    pub(crate) async fn state_to_show(&self) -> Result<State> {
        match self.client()?.state_within(SLOW_HUB).await {
            Err(err)
                if err
                    .downcast_ref::<reqwest::Error>()
                    .is_some_and(|e| e.is_timeout() && !e.is_connect()) =>
            {
                Err(err.context(format!(
                    "the hub is up but did not answer within {} s; try again",
                    SLOW_HUB.as_secs()
                )))
            }
            Err(err)
                if err
                    .downcast_ref::<reqwest::Error>()
                    .is_some_and(reqwest::Error::is_connect)
                    && self.paths.replica().exists() =>
            {
                let (s, note) = self.replica_state(&err)?;
                if let Some(note) = note {
                    eprintln!("agent-fleet: {note}");
                }
                Ok(s)
            }
            r => r,
        }
    }

    /// The local replica's state, with a note that names why (`err`) and its age.
    fn replica_state(&self, err: &anyhow::Error) -> Result<(State, Option<String>)> {
        // A page at a time: the whole log at once is over a GB on a long-lived replica (#2030).
        let replica = self.replica()?;
        let mut s = State::default();
        let mut after: Option<String> = None;
        loop {
            let page = replica.after(after.as_deref(), 1000)?;
            let Some(last) = page.last() else { break };
            after = Some(last.id.clone());
            for e in &page {
                s.apply(e);
            }
        }
        let age = s
            .last
            .as_deref()
            .and_then(|id| ulid::Ulid::from_string(id).ok())
            .map(|u| ui::ago(Utc::now(), chrono::DateTime::<Utc>::from(u.datetime())))
            .unwrap_or_else(|| "?".into());
        let note = format!("hub unreachable ({err}); local replica, last event {age} ago");
        Ok((s, Some(note)))
    }

    /// The local replica, without what the hub has refused since the host last ran.
    fn replica(&self) -> Result<Store> {
        let replica = Store::open(&self.paths.replica())?;
        // They are in a file beside the spool: no hub is asked.
        Client::new("", String::new(), self.paths.spool()).apply_verdicts(&replica)?;
        Ok(replica)
    }

    /// The hub's state, asked again after a pause while the hub is up but does not answer:
    /// folding the replica in its place costs a core and slows that hub further (#2030).
    pub(crate) async fn state_waiting(&self) -> Result<State> {
        let client = self.client()?;
        for pause in SLOW_HUB_PAUSES {
            match client.state_within(SLOW_HUB).await {
                Err(err)
                    if err
                        .downcast_ref::<reqwest::Error>()
                        .is_some_and(|e| e.is_timeout() && !e.is_connect()) =>
                {
                    eprintln!(
                        "agent-fleet: the hub is slow; asking again in {} s",
                        pause.as_secs()
                    );
                    tokio::time::sleep(pause).await;
                }
                r => return r,
            }
        }
        client.state_within(SLOW_HUB).await
    }

    /// The hub's event log, or the local replica's when the hub is unreachable.
    pub(crate) async fn events(&self) -> Result<Vec<Event>> {
        let unreachable = |err: &anyhow::Error| {
            err.downcast_ref::<reqwest::Error>()
                .is_some_and(|e| e.is_connect() || e.is_timeout())
        };
        match self.client()?.all_events().await {
            Ok(events) => Ok(events),
            Err(err) if unreachable(&err) && self.paths.replica().exists() => self.replica()?.all(),
            Err(err) => Err(err),
        }
    }

    /// A full agent id from a short name, among the agents that are up.
    pub(crate) async fn resolve_agent(&self, name: &str) -> Result<String> {
        resolve_in(&self.state().await, name)
    }

    /// `me`, a full `agent:` id, or the short name of an agent that is up. A role can be
    /// declared before an agent's first `agent.up`, so a name that is not up is an error that
    /// asks for the full id.
    pub(crate) async fn role_agent(&self, name: &str) -> Result<String> {
        if name == "me" {
            return Ok(self.me().await?.id);
        }
        self.resolve_agent(name).await.map_err(|err| {
            if err.to_string().starts_with("no agent named") {
                anyhow::anyhow!(
                    "{err:#}; pass the full id (agent:<host>/<session>/<name>) to declare a role before the agent's first agent.up"
                )
            } else {
                err
            }
        })
    }

    /// Prints what became of a write; the terminal app says it in its own line.
    fn wrote(&self, line: &str) {
        if !matches!(self.cli.cmd, Cmd::Tui { .. }) {
            println!("{line}");
        }
    }

    pub(crate) async fn write(&self, e: Envelope<Known>) -> Result<String> {
        let (ty, id) = (e.body.type_name(), e.id.clone());
        // A handoff request is a state-machine move: it is decided against the hub's present
        // and never spooled into a future the table may already have moved on (#640).
        if matches!(&e.body, Known::SpawnRequested(r) if r.replaces.is_some()) {
            let duplicate = self.client()?.write_exclusive(&e).await?;
            self.wrote(&format!(
                "{ty} {id}{}",
                if duplicate {
                    " (already in the log)"
                } else {
                    ""
                }
            ));
            return Ok(id);
        }
        self.wrote(&match self.client()?.write(&e).await? {
            Sent::Accepted { duplicate: false } => format!("{ty} {id}"),
            Sent::Accepted { duplicate: true } => format!("{ty} {id} (already in the log)"),
            Sent::Spooled(why) => {
                format!("{ty} {id} spooled ({why}); replays on the next write")
            }
        });
        Ok(id)
    }

    pub(crate) async fn task_event(&self, task: &str, body: Known) -> Result<String> {
        if matches!(body, Known::TaskUnassigned(_) | Known::TaskState(_)) {
            // Ownership writes are decided against the hub's present, never against a replica
            // that may predate a reclaim: a spooled `done` whose attempt no longer fits would be
            // rejected later, after the agent had already been told it was queued.
            let s = self.client()?.state().await.map_err(|err| {
                anyhow::anyhow!(
                    "could not read the hub's current state ({err:#}); the ownership write is refused, not spooled"
                )
            })?;
            let task = self.task_id(task);
            let task = s.renamed_to(&task).cloned().unwrap_or(task);
            let attempt = s
                .tasks
                .get(&task)
                .and_then(|t| t.attempt())
                .map(String::from);
            return self.ownership_write(&task, body, attempt).await;
        }
        let task = self.task_id(task);
        let e = Envelope::new(self.me().await?, self.project_of(&task), body).task(&task);
        self.write(e).await
    }

    /// An ownership write that names `attempt`, the attempt its writer decided on, and is sent
    /// to the hub or not at all: the hub refuses it once a newer claim has replaced that attempt.
    async fn ownership_write(
        &self,
        task: &str,
        body: Known,
        attempt: Option<String>,
    ) -> Result<String> {
        let task = self.task_id(task);
        let mut e = Envelope::new(self.me().await?, self.project_of(&task), body).task(&task);
        if let Some(attempt) = attempt {
            e = e.re(attempt);
        }
        let id = self.write_unspooled(&e).await?;
        if matches!(e.body, Known::TaskUnassigned(_)) {
            self.give_back(&e).await.map_err(|err| {
                anyhow::anyhow!("{task} is released, and still reads working: {err:#}")
            })?;
        }
        Ok(id)
    }

    /// #2576: what a release left `working` with no owner is work to claim again, so it goes
    /// back to `submitted`, written by who released it.
    async fn give_back(&self, release: &Envelope<Known>) -> Result<()> {
        let s = self.client()?.state().await?;
        let id = release.task.as_deref().unwrap_or_default();
        let left = s.tasks.get(id);
        let Some(t) = left.filter(|t| t.state() == TaskState::Working && t.owner().is_none())
        else {
            return Ok(());
        };
        let body = Known::TaskState(TaskStateChanged {
            state: TaskState::Submitted,
            reason: Some("released".into()),
        });
        let mut back = Envelope::new(release.actor.clone(), &release.project, body).task(id);
        if let Some(attempt) = t.attempt() {
            back = back.re(attempt);
        }
        // Releasing what was ownerless is anybody's no-op; giving it back is not.
        if s.refuses_task_event(&back.clone().into_event()).is_none() {
            self.write_unspooled(&back).await?;
        }
        Ok(())
    }

    /// A write decided against the hub's present: sent or refused, never spooled, so a read
    /// right after it sees it folded.
    pub(crate) async fn write_unspooled(&self, e: &Envelope<Known>) -> Result<String> {
        let (ty, id) = (e.body.type_name(), e.id.clone());
        self.client()?.write_unspooled(e).await?;
        self.wrote(&format!("{ty} {id}"));
        Ok(id)
    }

    /// The `ask.raised` id `ask` names: the id itself, or a task with exactly one open ask —
    /// several get listed with their questions so the caller can pick one.
    pub(crate) async fn ask_id(&self, ask: &str) -> Result<String> {
        let s = self.state().await?;
        match s.asks.get(ask) {
            Some(
                crate::state::AskState::Open(_)
                | crate::state::AskState::Passed(_)
                | crate::state::AskState::Pending(_),
            ) => {
                return Ok(ask.to_string());
            }
            Some(crate::state::AskState::Answered(_) | crate::state::AskState::Withdrawn(_)) => {
                bail!("{ask} {}", s.closed_how(ask).unwrap_or_default())
            }
            None => {}
        }
        let task = self.task_id(ask);
        let open: Vec<(&String, &crate::state::Ask)> = s
            .asks
            .iter()
            .filter_map(|(id, a)| {
                a.open()
                    .filter(|a| a.task.as_deref() == Some(task.as_str()))
                    .map(|a| (id, a))
            })
            .collect();
        match open.as_slice() {
            [(id, _)] => Ok((*id).clone()),
            [] => bail!("no open ask {ask}"),
            _ => {
                let list = open
                    .iter()
                    .map(|(id, a)| format!("  {id}  {}", a.question.lines().next().unwrap_or("")))
                    .collect::<Vec<_>>()
                    .join("\n");
                bail!("several open asks on {task}; pass the id:\n{list}")
            }
        }
    }
}

/// The extra trees every instance on this machine, and the one in `own`, attributes to its
/// agents.
pub(crate) fn attributions(own: &std::path::Path) -> Result<crate::sweep::Attribution> {
    let mut all = crate::sweep::Attribution::new();
    let dirs = Paths::instance_dirs().context("the instances cannot be listed")?;
    let dirs = dirs.into_iter().map(|(_, d)| d.into());
    for dir in dirs.chain([own.to_path_buf()]) {
        for (agent, trees) in crate::sweep::read(&dir)? {
            all.entry(agent).or_default().extend(trees);
        }
    }
    Ok(all)
}

/// The checkout of every repository connected on this machine: the `[repos]` of `own`'s
/// fleet.toml and of every other instance's, and the `--repo` flags of their hosts.
pub(crate) fn connected(own: &str) -> Result<Vec<std::path::PathBuf>> {
    let dirs = Paths::instance_dirs().context("the instances cannot be listed")?;
    let instances = dirs.into_iter().map(|(name, data)| {
        let config = crate::fleet_config::machine_dir(&name);
        (std::path::PathBuf::from(data), config)
    });
    let mut all = served_by(instances)?;
    if let Some(dir) = crate::fleet_config::machine_dir(own) {
        all.extend(fleet_config::registered(&dir)?.into_values());
    }
    Ok(all)
}

/// What the instances with these data and config folders serve.
fn served_by(
    instances: impl Iterator<Item = (std::path::PathBuf, Option<std::path::PathBuf>)>,
) -> Result<Vec<std::path::PathBuf>> {
    let mut all = Vec::new();
    for (data, config) in instances {
        all.extend(crate::fleet_config::served(&data, config.as_deref())?.into_values());
    }
    Ok(all)
}

/// A folder under `instances/` that is no fleet to ask after: no file of one, or only a drained
/// spool (#2623). Any other is read, and one that cannot be keeps every tree.
fn not_an_instance(dir: &std::path::Path) -> bool {
    worktree::no_fleet_files(&[dir.to_path_buf()]) || client::only_a_drained_spool(dir)
}

/// The state of each instance on this machine that has a fleet, by name, but the one whose data
/// dir is `own` (a canonical path).
pub(crate) async fn other_instances(own: Option<String>) -> Result<Vec<(String, Result<State>)>> {
    let all = Paths::instance_dirs().context("the instances cannot be listed")?;
    let mut out = Vec::new();
    for (name, dir) in all {
        if own.as_ref() == Some(&dir) || not_an_instance(std::path::Path::new(&dir)) {
            continue;
        }
        let state = state_of_another(&name, dir.into()).await;
        out.push((name, state));
    }
    Ok(out)
}

/// The state of another fleet of this machine. One with no hub's address is as one whose hub is
/// not reached: its replica is read where it has one. With none it is an error, never an empty
/// fleet, and that keeps every tree.
async fn state_of_another(name: &str, dir: std::path::PathBuf) -> Result<State> {
    let mut cli = Cli::try_parse_from(["agent-fleet", "tui"])?;
    let paths = Paths { dir };
    (cli.instance, cli.hub, cli.token_file) = (name.into(), None, Some(paths.token()));
    let ctx = Ctx { cli, paths };
    let read = match ctx.hubs() {
        Err(no_hub) if ctx.paths.replica().exists() => ctx.replica_state(&no_hub),
        _ => ctx.snapshot_state().await,
    };
    read.map(|(state, _)| state)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_drained_spool_is_no_instance() {
        let dir = |files: &[(&str, &str)]| {
            let d = tempfile::tempdir().unwrap();
            for (name, text) in files {
                std::fs::write(d.path().join(name), text).unwrap();
            }
            d
        };
        let drained: &[(&str, &str)] =
            &[("spool.jsonl", ""), ("spool.lock", ""), ("spool.flush", "")];
        assert!(not_an_instance(dir(drained).path()));
        for read in [
            ("spool.jsonl", "{}\n"),
            ("spool.rejected.jsonl", "{}\n"),
            ("spool.verdicts.jsonl", "{}\n"),
            ("hub", "http://127.0.0.1:1"),
            ("brief.md", ""),
        ] {
            let mut files = drained.to_vec();
            files.retain(|(name, _)| *name != read.0);
            files.push(read);
            assert!(!not_an_instance(dir(&files).path()), "{read:?}");
        }
    }

    /// #3016: its agents' trees stay theirs, and it does not keep every other tree for good.
    #[tokio::test]
    async fn another_fleet_with_no_hubs_address_is_read_from_its_replica_or_not_at_all() {
        let dir = tempfile::tempdir().unwrap();
        let read = || state_of_another("side", dir.path().into());
        std::fs::write(dir.path().join("token"), "t").unwrap();
        assert!(read().await.is_err(), "no replica");
        let me = Actor {
            kind: ActorKind::Agent,
            id: "agent:h/side/a".into(),
        };
        let up = serde_json::json!({ "agent": me.id, "host": "h", "state": "idle" });
        let up = Known::AgentUp(serde_json::from_value(up).unwrap());
        let e = Envelope::new(me, "p", up);
        let e = serde_json::from_value(serde_json::to_value(&e).unwrap()).unwrap();
        let replica = Store::open(&dir.path().join("replica.db")).unwrap();
        replica.append(&e).unwrap();
        assert!(read().await.unwrap().agents.contains_key("agent:h/side/a"));
        // The fleet's own commands stop all the same.
        let mut cli = Cli::try_parse_from(["agent-fleet", "tui"]).unwrap();
        (cli.instance, cli.hub) = ("side".into(), None);
        let paths = Paths {
            dir: dir.path().into(),
        };
        assert!(Ctx { cli, paths }.snapshot_state().await.is_err());
    }

    /// #3060: `--repo` connects as `[repos]` does, for the hosts of the other instances too.
    #[tokio::test]
    async fn a_repository_served_by_a_flag_alone_is_connected_for_every_instance() {
        let dir = tempfile::tempdir().unwrap();
        let [flags, toml] = ["flags", "toml"].map(|n| dir.path().join(n));
        let flag = [("o/flag".to_string(), "/co/flag".into())].into();
        let _held = fleet_config::note_flags(&flags, &flag).await.unwrap();
        std::fs::create_dir(&toml).unwrap();
        let file = toml.join("fleet.toml");
        std::fs::write(&file, "[repos]\n\"o/toml\" = \"/co/toml\"\n").unwrap();
        let all = || {
            let own = (toml.clone(), Some(toml.clone()));
            served_by([(flags.clone(), None), own].into_iter())
        };
        let want: Vec<std::path::PathBuf> = vec!["/co/flag".into(), "/co/toml".into()];
        assert_eq!(all().unwrap(), want);
        std::fs::write(&file, "[repos").unwrap();
        assert!(all().is_err(), "one that cannot be read is no empty one");
    }

    #[tokio::test]
    async fn the_board_opens_at_the_hub_in_use_and_not_at_the_list() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let dir = tempfile::tempdir().unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let up = format!("http://{}", listener.local_addr().unwrap());
        let answers = tokio::spawn(async move {
            while let Ok((mut one, _)) = listener.accept().await {
                let _ = one.read(&mut [0; 2048]).await;
                let _ = (one.write_all(b"HTTP/1.1 200 OK\r\ncontent-length: 0\r\n\r\n")).await;
            }
        });
        let down = "http://127.0.0.1:1";
        for (list, used) in [
            (format!("{down}, {up}/"), &*up),
            (up.clone(), &up),
            // None answers: one address all the same.
            (format!("{down},http://127.0.0.1:2"), down),
        ] {
            let ctx = ctx_with_replica(dir.path(), &list, &["tui"]);
            assert_eq!(tui::Fleet::hub(&ctx).await, used, "{list}");
        }
        answers.abort();
    }

    #[tokio::test]
    async fn an_ownership_write_is_refused_not_spooled_from_a_replica() {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().join("data");
        std::fs::create_dir_all(&data).unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let app = hub::router(
            hub::Hub::new(Store::open(&data.join("replica.db")).unwrap()).unwrap(),
            "tok".into(),
        );
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let token = dir.path().join("token");
        std::fs::write(&token, "tok").unwrap();
        let owner = "agent:h/s/a";
        let seed = Client::new(&base, "tok".into(), data.join("spool.jsonl"));
        seed.write_exclusive(
            &Envelope::new(
                Actor {
                    kind: ActorKind::Agent,
                    id: owner.into(),
                },
                "p",
                Known::TaskAssigned(TaskAssigned {
                    expect: None,
                    agent: owner.into(),
                    lead: None,
                }),
            )
            .task("task:p/1"),
        )
        .await
        .unwrap();
        server.abort();

        let cli = Cli::try_parse_from(vec![
            "agent-fleet".into(),
            "--hub".into(),
            base,
            "--token-file".into(),
            token.to_string_lossy().into_owned(),
            "--as".into(),
            owner.into(),
            "--project".into(),
            "p".into(),
            "task".into(),
            "done".into(),
            "task:p/1".into(),
        ])
        .unwrap();
        let ctx = Ctx {
            cli,
            paths: Paths { dir: data.clone() },
        };
        let err = ctx
            .task_event(
                "task:p/1",
                Known::TaskState(TaskStateChanged {
                    state: TaskState::Completed,
                    reason: None,
                }),
            )
            .await
            .unwrap_err();
        assert!(err.to_string().contains("not spooled"), "{err:#}");
        assert!(!data.join("spool.jsonl").exists());
    }

    /// The context of `args` run by `agent:h/s/a`, with a replica that knows the agent
    /// `agent:h/s/b` is up.
    fn ctx_with_replica(dir: &std::path::Path, hub: &str, args: &[&str]) -> Ctx {
        let token = dir.join("token");
        std::fs::write(&token, "tok").unwrap();
        let mut argv = vec!["agent-fleet", "--hub", hub, "--token-file"];
        argv.extend([token.to_str().unwrap(), "--as", "agent:h/s/a"]);
        argv.extend(["--project", "p"]);
        argv.extend(args);
        let ctx = Ctx {
            cli: Cli::try_parse_from(argv).unwrap(),
            paths: Paths {
                dir: dir.to_path_buf(),
            },
        };
        let up = Envelope::new(
            Actor {
                kind: ActorKind::Host,
                id: "host:h".into(),
            },
            "p",
            Known::AgentUp(crate::event::AgentUp {
                agent: "agent:h/s/b".into(),
                host: "h".into(),
                kind: None,
                state: crate::event::AgentState::Idle,
                pane: None,
            }),
        );
        let replica = Store::open(&ctx.paths.replica()).unwrap();
        replica.append(&up.into_event()).unwrap();
        ctx
    }

    /// Takes connections (the backlog does) and never answers.
    async fn hung_hub() -> (tokio::net::TcpListener, String) {
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", l.local_addr().unwrap());
        (l, url)
    }

    #[tokio::test]
    async fn a_command_that_shows_the_state_does_not_fold_the_replica_for_a_hung_hub() {
        let dir = tempfile::tempdir().unwrap();
        let (_hub, url) = hung_hub().await;
        let up = ctx_with_replica(dir.path(), &url, &["ps"]);
        let err = up.state_to_show().await.unwrap_err();
        assert!(format!("{err:#}").contains("the hub is up"), "{err:#}");
        // No hub at all: the replica, as before.
        let down = ctx_with_replica(dir.path(), "http://127.0.0.1:1", &["ps"]);
        let s = down.state_to_show().await.unwrap();
        assert!(s.agents.contains_key("agent:h/s/b"));
    }

    #[tokio::test]
    async fn a_hub_slow_once_is_asked_again_before_the_replica() {
        let dir = tempfile::tempdir().unwrap();
        let (listener, url) = hung_hub().await;
        let store = Store::open(&dir.path().join("hub.db")).unwrap();
        let asked = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let slow_once = axum::middleware::from_fn(
            move |req: axum::extract::Request, next: axum::middleware::Next| {
                let n = asked.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                async move {
                    if n == 0 {
                        tokio::time::sleep(SLOW_HUB * 3).await;
                    }
                    next.run(req).await
                }
            },
        );
        let app = hub::router(hub::Hub::new(store).unwrap(), "tok".into()).layer(slow_once);
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let ctx = ctx_with_replica(dir.path(), &url, &["ps"]);
        let (s, note) = ctx.snapshot_state().await.unwrap();
        assert_eq!(note, None);
        assert!(
            !s.agents.contains_key("agent:h/s/b"),
            "the hub's, not the replica's"
        );
    }

    #[tokio::test]
    async fn a_replica_longer_than_a_page_is_folded_to_its_end() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = ctx_with_replica(dir.path(), "http://127.0.0.1:1", &["ps"]);
        let replica = Store::open(&ctx.paths.replica()).unwrap();
        for i in 0..1000 {
            let up = Envelope::new(
                Actor {
                    kind: ActorKind::Host,
                    id: "host:h".into(),
                },
                "p",
                Known::AgentUp(crate::event::AgentUp {
                    agent: format!("agent:h/s/n-{i}"),
                    host: "h".into(),
                    kind: None,
                    state: crate::event::AgentState::Idle,
                    pane: None,
                }),
            );
            replica.append(&up.into_event()).unwrap();
        }
        let (s, note) = ctx.snapshot_state().await.unwrap();
        assert!(note.is_some());
        assert_eq!(s.agents.len(), 1001);
    }

    /// An agent seldom repeats a tell that failed: a hub that hangs must not lose it (#1374).
    #[tokio::test]
    async fn a_tell_to_a_hub_that_never_answers_is_spooled() {
        let dir = tempfile::tempdir().unwrap();
        let (_hub, url) = hung_hub().await;
        let args = ["tell", "b", "FYI", "o/r#1", "kept"];
        let ctx = ctx_with_replica(dir.path(), &url, &args);
        // This post waits for an answer that never comes.
        crate::client::SHORT_POST.set(Some(std::time::Duration::from_secs(3)));
        crate::cli::tells::tell(&ctx).await.unwrap();
        let spool = std::fs::read_to_string(ctx.paths.spool()).unwrap();
        assert!(
            spool.contains("agent:h/s/b") && spool.contains("kept"),
            "{spool}"
        );
    }

    /// #608: the hub would refuse it later, after the command said it replays.
    #[tokio::test]
    async fn a_dep_on_an_unknown_task_is_refused_with_a_hung_hub_too() {
        let dir = tempfile::tempdir().unwrap();
        let (_hub, url) = hung_hub().await;
        let args = ["dep", "add", "task:p/none", "task:p/other"];
        let ctx = ctx_with_replica(dir.path(), &url, &args);
        let err = crate::cli::tasks::dep(&ctx).await.unwrap_err();
        assert!(err.to_string().contains("no task task:p/none"), "{err:#}");
        assert!(!ctx.paths.spool().exists());
    }

    /// The unread brake of a merge and the caps of a spawn are checked against the replica: with
    /// no state, both would pass.
    #[tokio::test]
    async fn a_merge_and_a_spawn_see_the_fleet_with_a_hung_hub() {
        let dir = tempfile::tempdir().unwrap();
        let (_hub, url) = hung_hub().await;
        let ctx = ctx_with_replica(dir.path(), &url, &["ps"]);
        let brake = crate::cli::merges::brake_state(&ctx).await.unwrap();
        assert!(brake.agents.contains_key("agent:h/s/b"));
        let (caps, note) = crate::cli::spawns::caps_state(&ctx).await.unwrap();
        assert!(caps.agents.contains_key("agent:h/s/b"));
        assert!(note.unwrap().starts_with("hub unreachable"));
    }

    #[tokio::test]
    async fn a_merge_and_a_spawn_are_refused_with_neither_a_hub_nor_a_replica() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = ctx_with_replica(dir.path(), "http://127.0.0.1:1", &["ps"]);
        std::fs::remove_file(ctx.paths.replica()).unwrap();
        let merge = crate::cli::merges::brake_state(&ctx).await.unwrap_err();
        assert!(merge.to_string().starts_with("merge refused"), "{merge:#}");
        let spawn = crate::cli::spawns::caps_state(&ctx).await.unwrap_err();
        assert!(spawn.to_string().starts_with("spawn refused"), "{spawn:#}");
    }

    #[tokio::test]
    async fn a_verdict_is_refused_not_spooled_when_the_hub_is_down() {
        // #871: a spooled verdict is not on the hub yet, so the read after it showed the older one.
        let dir = tempfile::tempdir().unwrap();
        let token = dir.path().join("token");
        std::fs::write(&token, "tok").unwrap();
        let cli = Cli::try_parse_from(vec![
            "agent-fleet".into(),
            "--hub".into(),
            "http://127.0.0.1:1".into(),
            "--token-file".into(),
            token.to_string_lossy().into_owned(),
            "task".into(),
            "done".into(),
            "task:p/1".into(),
        ])
        .unwrap();
        let ctx = Ctx {
            cli,
            paths: Paths {
                dir: dir.path().to_path_buf(),
            },
        };
        let e = Envelope::new(
            Actor {
                kind: ActorKind::Agent,
                id: "agent:h/s/lead".into(),
            },
            "p",
            Known::ReviewVerdict(crate::event::ReviewVerdict {
                repo: "o/r".into(),
                pr: 7,
                sha: "0123456789abcdef0123456789abcdef01234567".into(),
                verdict: crate::event::Verdict::Ready,
                at_head: None,
            }),
        );
        let err = ctx.write_unspooled(&e).await.unwrap_err();
        assert!(err.to_string().contains("not spooled"), "{err:#}");
        assert!(!dir.path().join("spool.jsonl").exists());
    }

    #[tokio::test]
    async fn an_ownership_write_names_the_current_attempt_end_to_end() {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().join("data");
        std::fs::create_dir_all(&data).unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let app = hub::router(
            hub::Hub::new(Store::open(&data.join("hub.db")).unwrap()).unwrap(),
            "tok".into(),
        );
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let token = dir.path().join("token");
        std::fs::write(&token, "tok").unwrap();
        let owner = "agent:h/s/a";
        let seed = Client::new(&base, "tok".into(), data.join("spool.jsonl"));
        let assignment = Envelope::new(
            Actor {
                kind: ActorKind::Agent,
                id: owner.into(),
            },
            "p",
            Known::TaskAssigned(TaskAssigned {
                expect: None,
                agent: owner.into(),
                lead: None,
            }),
        )
        .task("task:p/1");
        seed.write_exclusive(&assignment).await.unwrap();

        let cli = Cli::try_parse_from(vec![
            "agent-fleet".into(),
            "--hub".into(),
            base,
            "--token-file".into(),
            token.to_string_lossy().into_owned(),
            "--as".into(),
            owner.into(),
            "--project".into(),
            "p".into(),
            "task".into(),
            "done".into(),
            "task:p/1".into(),
        ])
        .unwrap();
        let ctx = Ctx {
            cli,
            paths: Paths { dir: data },
        };
        ctx.task_event(
            "task:p/1",
            Known::TaskState(TaskStateChanged {
                state: TaskState::Completed,
                reason: None,
            }),
        )
        .await
        .unwrap();

        let events = seed.all_events().await.unwrap();
        let done = events
            .iter()
            .find(|e| matches!(&e.body, Body::Known(Known::TaskState(_))))
            .expect("the state write reached the hub");
        assert_eq!(done.re.as_deref(), Some(assignment.id.as_str()));
        server.abort();
    }

    #[tokio::test]
    async fn a_release_by_hand_leaves_no_working_task_without_an_owner() {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().join("data");
        std::fs::create_dir_all(&data).unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let app = hub::router(
            hub::Hub::new(Store::open(&data.join("hub.db")).unwrap()).unwrap(),
            "tok".into(),
        );
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let token = dir.path().join("token");
        std::fs::write(&token, "tok").unwrap();
        let owner = "agent:h/s/a";
        let seed = Client::new(&base, "tok".into(), dir.path().join("seed-spool.jsonl"));
        let me = Actor {
            kind: ActorKind::Agent,
            id: owner.into(),
        };
        for task in ["task:p/1", "task:p/2"] {
            let claim = Known::TaskAssigned(TaskAssigned {
                expect: None,
                agent: owner.into(),
                lead: None,
            });
            seed.write_exclusive(&Envelope::new(me.clone(), "p", claim).task(task))
                .await
                .unwrap();
        }
        let cli = Cli::try_parse_from(vec![
            "agent-fleet".into(),
            "--hub".into(),
            base,
            "--token-file".into(),
            token.to_string_lossy().into_owned(),
            "--as".into(),
            owner.into(),
            "--project".into(),
            "p".into(),
            "tui".into(),
        ])
        .unwrap();
        let ctx = Ctx {
            cli,
            paths: Paths { dir: data },
        };
        let release = || Known::TaskUnassigned(TaskUnassigned { reason: None });
        // The command line's road.
        ctx.task_event("task:p/1", release()).await.unwrap();
        // One that waits for input keeps saying so, on the screen's road.
        let waits = Known::TaskState(TaskStateChanged {
            state: TaskState::InputRequired,
            reason: None,
        });
        ctx.task_event("task:p/2", waits).await.unwrap();
        let attempt = seed.state().await.unwrap().tasks["task:p/2"]
            .attempt()
            .map(String::from);
        <Ctx as tui::Fleet>::task(&ctx, "task:p/2", release(), attempt)
            .await
            .unwrap();

        let s = seed.state().await.unwrap();
        assert_eq!(s.tasks["task:p/1"].state(), TaskState::Submitted);
        assert_eq!(s.tasks["task:p/2"].state(), TaskState::InputRequired);
        server.abort();
    }

    #[tokio::test]
    async fn a_tui_task_action_on_a_replaced_attempt_is_refused_and_not_spooled() {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().join("data");
        std::fs::create_dir_all(&data).unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let app = hub::router(
            hub::Hub::new(Store::open(&data.join("hub.db")).unwrap()).unwrap(),
            "tok".into(),
        );
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let token = dir.path().join("token");
        std::fs::write(&token, "tok").unwrap();
        let owner = "agent:h/s/a";
        let seed = Client::new(&base, "tok".into(), dir.path().join("seed-spool.jsonl"));
        let me = Actor {
            kind: ActorKind::Agent,
            id: owner.into(),
        };
        let claim = || {
            Envelope::new(
                me.clone(),
                "p",
                Known::TaskAssigned(TaskAssigned {
                    expect: None,
                    agent: owner.into(),
                    lead: None,
                }),
            )
            .task("task:p/1")
        };
        let first = claim();
        seed.write_exclusive(&first).await.unwrap();
        let release = Envelope::new(
            me.clone(),
            "p",
            Known::TaskUnassigned(TaskUnassigned { reason: None }),
        )
        .task("task:p/1")
        .re(&first.id);
        seed.write_exclusive(&release).await.unwrap();
        seed.write_exclusive(&claim()).await.unwrap();

        let cli = Cli::try_parse_from(vec![
            "agent-fleet".into(),
            "--hub".into(),
            base,
            "--token-file".into(),
            token.to_string_lossy().into_owned(),
            "--as".into(),
            owner.into(),
            "--project".into(),
            "p".into(),
            "tui".into(),
        ])
        .unwrap();
        let ctx = Ctx {
            cli,
            paths: Paths { dir: data.clone() },
        };
        // The screen showed the first claim; the cancel was confirmed after the reclaim.
        let err = <Ctx as tui::Fleet>::task(
            &ctx,
            "task:p/1",
            Known::TaskState(TaskStateChanged {
                state: TaskState::Canceled,
                reason: None,
            }),
            Some(first.id.clone()),
        )
        .await
        .unwrap_err();
        assert!(format!("{err:#}").contains("older assignment"), "{err:#}");
        let events = seed.all_events().await.unwrap();
        assert!(
            !events
                .iter()
                .any(|e| matches!(&e.body, Body::Known(Known::TaskState(_)))),
            "the stale cancel did not land"
        );
        assert!(
            std::fs::read_to_string(data.join("spool.jsonl"))
                .unwrap_or_default()
                .is_empty(),
            "a refused ownership write is not spooled"
        );
        server.abort();
    }
}
