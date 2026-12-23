//! The context every command runs in: the parsed command line, the data directories, and the
//! hub client and fleet state reads and writes built on them.

pub(crate) use crate::agent_id::short;
use crate::*;

/// How long a command waits for the state of a hub that took its connection.
const SLOW_HUB: std::time::Duration =
    std::time::Duration::from_secs(if cfg!(test) { 3 } else { 60 });

impl tui::Fleet for Ctx {
    async fn snapshot(&self) -> Result<(State, Option<String>)> {
        self.snapshot_state().await
    }

    async fn flow(&self) -> Result<std::collections::BTreeMap<String, flow::ProjectFlow>> {
        Ok(serde_json::from_value(self.client()?.flow().await?)?)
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

    fn cli(&self) -> Vec<String> {
        // After a self-update the running binary's file is replaced: run the new one.
        let exe = std::env::current_exe().map_or_else(
            |_| "agent-fleet".to_string(),
            |p| {
                p.to_string_lossy()
                    .trim_end_matches(" (deleted)")
                    .to_string()
            },
        );
        let c = &self.cli;
        let mut v = vec![
            exe,
            "--instance".into(),
            c.instance.clone(),
            "--project".into(),
            c.project.clone(),
        ];
        for (flag, val) in [
            ("--hub", c.hub.clone()),
            (
                "--token-file",
                c.token_file.as_ref().map(|p| p.display().to_string()),
            ),
            ("--as", c.me.clone()),
            ("--host-name", c.host_name.clone()),
        ] {
            if let Some(val) = val {
                v.extend([flag.to_string(), val]);
            }
        }
        v
    }

    fn instance(&self) -> &str {
        &self.cli.instance
    }

    fn hub(&self) -> String {
        self.cli.hub.clone().unwrap_or_else(|| self.paths.hub_url())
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

pub(crate) fn read_token(ctx: &Ctx) -> Result<String> {
    let file = ctx
        .cli
        .token_file
        .clone()
        .unwrap_or_else(|| ctx.paths.token());
    client::read_token(&file)
}

/// Opens the hub's board in the default browser, signed in: the token rides in the URL fragment,
/// which the browser never sends to a server, and the page drops it from the address bar.
pub(crate) fn open_board(hub: &str, token: &str) -> Result<()> {
    match ui::open_in_browser(&format!("{hub}/#token={token}")) {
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

    pub(crate) fn client(&self) -> Result<Client> {
        let token_file = self
            .cli
            .token_file
            .clone()
            .unwrap_or_else(|| self.paths.token());
        // A sealed host's token is its own hub's: a token file named for this dir is read
        // instead (`other_instances`).
        let named = self.cli.token_file.as_ref() == Some(&self.paths.token());
        Ok(Client::new(
            &self.cli.hub.clone().unwrap_or_else(|| self.paths.hub_url()),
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

    pub(crate) async fn me(&self) -> Result<Actor> {
        if let Some(id) = &self.cli.me {
            return Ok(Actor {
                kind: ActorKind::Agent,
                id: id.clone(),
            });
        }
        self.pane_agent().await
    }

    /// The agent this herdr pane holds, answered by herdr itself.
    async fn pane_agent(&self) -> Result<Actor> {
        if let (Ok("1"), Ok(pane), Ok(sock)) = (
            std::env::var("HERDR_ENV").as_deref(),
            std::env::var("HERDR_PANE_ID"),
            std::env::var("HERDR_SOCKET_PATH"),
        ) {
            // herdr leaves HERDR_SESSION unset in its default session (#146).
            let session = std::env::var("HERDR_SESSION").unwrap_or_else(|_| "default".into());
            // The pane id stands in only for an agent herdr knows to be unnamed, as `agent-fleet host`
            // does; a failed lookup must not quietly give this agent a second identity.
            let got = host::herdr_call(&mux::Mux::herdr(sock), "agent.get", json!({ "target": pane }))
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
        bail!("who is writing? pass --as agent:<host>/<session>/<name> or set AGENT_FLEET_AGENT")
    }

    /// Who a PR evidence command writes as. The hub does not authenticate the writer per agent,
    /// so in a herdr pane it pins the pane's own agent — a `--as` or `AGENT_FLEET_AGENT`
    /// that disagrees is refused rather than let an agent write in another's name.
    pub(crate) async fn pane_pinned_me(&self) -> Result<Actor> {
        let in_pane = matches!(std::env::var("HERDR_ENV").as_deref(), Ok("1"))
            && std::env::var("HERDR_PANE_ID").is_ok()
            && std::env::var("HERDR_SOCKET_PATH").is_ok();
        if !in_pane {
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

    /// The hub's state, or the local replica's with a note saying so when the hub is unreachable.
    pub(crate) async fn snapshot_state(&self) -> Result<(State, Option<String>)> {
        self.hub_or_replica(false).await
    }

    /// `snapshot_state`, for a command that sends something: a hub that is up but does not answer
    /// counts as unreachable once waited for, so the message reaches the spool and is not lost.
    pub(crate) async fn snapshot_to_send(&self) -> Result<(State, Option<String>)> {
        self.hub_or_replica(true).await
    }

    async fn hub_or_replica(&self, sends: bool) -> Result<(State, Option<String>)> {
        let failed = |err: &anyhow::Error, how: fn(&reqwest::Error) -> bool| {
            err.downcast_ref::<reqwest::Error>().is_some_and(how)
        };
        let slow = |err: &anyhow::Error| {
            failed(err, reqwest::Error::is_timeout) && !failed(err, reqwest::Error::is_connect)
        };
        let unreachable =
            |err: &anyhow::Error| failed(err, reqwest::Error::is_connect) || (sends && slow(err));
        match self.client()?.state_within(SLOW_HUB).await {
            Ok(s) => Ok((s, None)),
            // It took the connection, so it is up: busy, or folding its log after a restart. A
            // fold of the replica here costs minutes of a core and slows it further (#1374).
            Err(err) if slow(&err) && !unreachable(&err) => Err(err.context(format!(
                "the hub is up but did not answer within {} s; try again",
                SLOW_HUB.as_secs()
            ))),
            // Only an unreachable hub falls back; a 401 or a 500 is a problem to see, not hide.
            Err(err) if unreachable(&err) && self.paths.replica().exists() => {
                let s = State::fold(&self.replica_events()?);
                let age = s
                    .last
                    .as_deref()
                    .and_then(|id| ulid::Ulid::from_string(id).ok())
                    .map(|u| ui::ago(Utc::now(), chrono::DateTime::<Utc>::from(u.datetime())))
                    .unwrap_or_else(|| "?".into());
                let note = format!("hub unreachable ({err}); local replica, last event {age} ago");
                Ok((s, Some(note)))
            }
            Err(err) => Err(err),
        }
    }

    /// The local replica's log, without what the hub has refused since the host last ran.
    fn replica_events(&self) -> Result<Vec<Event>> {
        let replica = Store::open(&self.paths.replica())?;
        self.client()?.apply_verdicts(&replica)?;
        replica.all()
    }

    /// The hub's event log, or the local replica's when the hub is unreachable.
    pub(crate) async fn events(&self) -> Result<Vec<Event>> {
        let unreachable = |err: &anyhow::Error| {
            err.downcast_ref::<reqwest::Error>()
                .is_some_and(|e| e.is_connect() || e.is_timeout())
        };
        match self.client()?.all_events().await {
            Ok(events) => Ok(events),
            Err(err) if unreachable(&err) && self.paths.replica().exists() => self.replica_events(),
            Err(err) => Err(err),
        }
    }

    /// A full agent id from a short name, among the agents that are up.
    pub(crate) async fn resolve_agent(&self, name: &str) -> Result<String> {
        // A pane id (`w1:p2`) has a colon too; only `agent:` makes a full id.
        if name.starts_with("agent:") {
            // With no hub to ask, the id as given: the hub rewrites a replaced one itself.
            return Ok(match self.snapshot_to_send().await {
                Ok((s, _)) => s.current(name).to_string(),
                Err(_) => name.to_string(),
            });
        }
        up_named(&self.snapshot_to_send().await?.0, name)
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

    pub(crate) async fn write(&self, e: Envelope<Known>) -> Result<String> {
        let (ty, id) = (e.body.type_name(), e.id.clone());
        // A handoff request is a state-machine move: it is decided against the hub's present
        // and never spooled into a future the table may already have moved on (#640).
        if matches!(&e.body, Known::SpawnRequested(r) if r.replaces.is_some()) {
            let duplicate = self.client()?.write_exclusive(&e).await?;
            println!(
                "{ty} {id}{}",
                if duplicate {
                    " (already in the log)"
                } else {
                    ""
                }
            );
            return Ok(id);
        }
        match self.client()?.write(&e).await? {
            Sent::Accepted { duplicate: false } => println!("{ty} {id}"),
            Sent::Accepted { duplicate: true } => println!("{ty} {id} (already in the log)"),
            Sent::Spooled(why) => {
                println!("{ty} {id} spooled ({why}); replays on the next write")
            }
        }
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
        self.write_unspooled(&e).await
    }

    /// A write decided against the hub's present: sent or refused, never spooled, so a read
    /// right after it sees it folded.
    pub(crate) async fn write_unspooled(&self, e: &Envelope<Known>) -> Result<String> {
        let (ty, id) = (e.body.type_name(), e.id.clone());
        self.client()?.write_unspooled(e).await?;
        println!("{ty} {id}");
        Ok(id)
    }

    /// The `ask.raised` id `ask` names: the id itself, or a task with exactly one open ask —
    /// several get listed with their questions so the caller can pick one.
    pub(crate) async fn ask_id(&self, ask: &str) -> Result<String> {
        let s = self.state().await?;
        match s.asks.get(ask) {
            Some(crate::state::AskState::Open(_) | crate::state::AskState::Pending(_)) => {
                return Ok(ask.to_string());
            }
            Some(crate::state::AskState::Answered(_)) => bail!("{ask} is already answered"),
            Some(crate::state::AskState::Withdrawn(_)) => bail!("{ask} is already withdrawn"),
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
/// fleet.toml and of every other instance's.
pub(crate) fn connected(own: &str) -> Result<Vec<std::path::PathBuf>> {
    let dirs = Paths::instance_dirs().context("the instances cannot be listed")?;
    let mut all = Vec::new();
    for name in dirs.iter().map(|(name, _)| name.as_str()).chain([own]) {
        if let Some(dir) = crate::fleet_config::machine_dir(name) {
            all.extend(crate::setup::registered(&dir)?.into_values());
        }
    }
    Ok(all)
}

/// The state of each instance on this machine that has a fleet, by name, but the one whose data
/// dir is `own` (a canonical path).
pub(crate) async fn other_instances(own: Option<String>) -> Result<Vec<(String, Result<State>)>> {
    let all = Paths::instance_dirs().context("the instances cannot be listed")?;
    let mut out = Vec::new();
    for (name, dir) in all {
        if own.as_ref() == Some(&dir) || worktree::no_fleet_files(&[dir.clone().into()]) {
            continue;
        }
        let mut cli = Cli::try_parse_from(["agent-fleet", "tui"])?;
        let paths = Paths { dir: dir.into() };
        (cli.instance, cli.hub, cli.token_file) = (name.clone(), None, Some(paths.token()));
        let ctx = Ctx { cli, paths };
        out.push((name, ctx.snapshot_state().await.map(|(s, _)| s)));
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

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
                }),
            )
            .await
            .unwrap_err();
        assert!(err.to_string().contains("not spooled"), "{err:#}");
        assert!(!data.join("spool.jsonl").exists());
    }

    #[tokio::test]
    async fn only_a_hub_that_takes_no_connection_makes_a_command_fold_the_replica() {
        let dir = tempfile::tempdir().unwrap();
        let token = dir.path().join("token");
        std::fs::write(&token, "tok").unwrap();
        // Takes connections (the backlog does) and never answers.
        let slow = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let ctx = |hub: String| Ctx {
            cli: Cli::try_parse_from([
                "agent-fleet",
                "--hub",
                &hub,
                "--token-file",
                &token.to_string_lossy(),
                "ps",
            ])
            .unwrap(),
            paths: Paths {
                dir: dir.path().to_path_buf(),
            },
        };
        let up = ctx(format!("http://{}", slow.local_addr().unwrap()));
        Store::open(&up.paths.replica()).unwrap();
        let err = up.snapshot_state().await.unwrap_err();
        assert!(format!("{err:#}").contains("the hub is up"), "{err:#}");
        let down = ctx("http://127.0.0.1:1".into());
        let (_, note) = down.snapshot_state().await.unwrap();
        assert!(note.unwrap().starts_with("hub unreachable"));
    }

    /// An agent seldom repeats a tell that failed: a hub that hangs must not lose it (#1374).
    #[tokio::test]
    async fn a_tell_to_a_hub_that_never_answers_is_spooled() {
        let dir = tempfile::tempdir().unwrap();
        let token = dir.path().join("token");
        std::fs::write(&token, "tok").unwrap();
        let slow = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let hub = format!("http://{}", slow.local_addr().unwrap());
        let ctx = Ctx {
            cli: Cli::try_parse_from([
                "agent-fleet",
                "--hub",
                hub.as_str(),
                "--token-file",
                token.to_str().unwrap(),
                "--as",
                "agent:h/s/a",
                "tell",
                "b",
                "FYI",
                "o/r#1",
                "kept",
            ])
            .unwrap(),
            paths: Paths {
                dir: dir.path().to_path_buf(),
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
        crate::cli::tells::tell(&ctx).await.unwrap();
        let spool = std::fs::read_to_string(ctx.paths.spool()).unwrap();
        assert!(
            spool.contains("agent:h/s/b") && spool.contains("kept"),
            "{spool}"
        );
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
