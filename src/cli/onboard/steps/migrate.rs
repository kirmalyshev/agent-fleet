//! The move of a running fleet from panes into services, and back (#1901). How far it is, and its
//! table, are `super::super::shift`: each state is written before its work starts, and each run
//! looks first at what runs. No agent is ended or started again.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::process::Command;
use std::time::Duration;

use anyhow::{Result, bail};
use chrono::{DateTime, Utc};
use serde_json::json;

use super::super::made::{Made, Proven, Role, Stands, close, read, stands};
use super::super::run::{self, Agreed};
use super::super::shift::{At, Back, Consent};
use super::super::stop::Halt;
use super::super::units::{self, Unit};
use super::{
    Answers, Ctx, HUB_PORT, HUB_WAIT, Panes, REPORT_WAIT, ask, child_named, command_line, exe_name,
    good, hub_says, lasting, local, multiplexer, named, note, own_unit, pending, reported, say,
    say_limits, services_possible, session_of, state, tmux_unit, until,
};
use crate::batch::BatchPhase;
use crate::client::{DEFAULT_INSTANCE, HubSays};
use crate::fleet_config::{self, MuxKind};
use crate::mux::herdr_call;
use crate::program::Program;
use crate::spawn::CUTOFF_MIN_AGE;
use crate::state::{HostUpdate, REQUEST_MAX_AGE, Spawn, State};
use crate::{fleet_config::host_runs, kill, platform, service_unit};

/// How long a service is watched before it counts as up.
const PROOF: Duration = Duration::from_secs(60);

/// [`PROOF`], or the shorter time a test sets for a case that is not about it.
fn proof() -> Duration {
    let set = std::env::var("AGENT_FLEET_TEST_PROOF_S").ok();
    let set = set.and_then(|s| s.parse().ok());
    set.map_or(PROOF, Duration::from_secs)
}
/// How long a program has to end after it was interrupted.
const END_WAIT: Duration = Duration::from_secs(60);
/// How long the host's move waits for a spawn or other work that began since the yes.
const WORK_WAIT: Duration = Duration::from_secs(300);
/// How long a command that asks what a service could read has.
const READ_WAIT: Duration = Duration::from_secs(30);

/// Whether this run of `setup` is a move, or finishes one.
pub(super) fn wanted(at: At, answers: &Answers, made: &Made, running: bool) -> bool {
    let in_panes = [Role::Hub, Role::Host]
        .iter()
        .all(|r| made.pane(*r).is_some());
    match at {
        At::Panes => answers.service && in_panes && running,
        At::Services => answers.no_service,
        At::Removing => false,
        At::Written
        | At::HubMoving
        | At::HubMoved
        | At::HostMoving
        | At::HostMoved
        | At::GoingBack { .. } => true,
    }
}

/// What a move works with.
struct Move<'a> {
    ctx: &'a Ctx,
    dir: &'a Path,
    kind: MuxKind,
    panes: Panes,
    attempt: u32,
    hub: Unit<'static>,
    host: Unit<'static>,
    tmux: Option<Unit<'static>>,
    listen: String,
}

pub(super) async fn run(
    ctx: &Ctx,
    dir: &Path,
    kind: MuxKind,
    answers: &Answers,
    person: bool,
) -> Result<()> {
    let data = &ctx.paths.dir;
    if !services_possible("leave the fleet as it is")? {
        return Ok(());
    }
    let _lock = run::move_lock(data)?;
    let at = run::stands(data)?;
    let mut moving = Move::look(ctx, dir, kind, answers, run::take_over(data)?).await?;
    match at {
        At::GoingBack { why } => moving.back(why).await,
        At::Services if answers.no_service => {
            moving.no_open_work(at).await?;
            moving.agree(at, answers, person).await?;
            // Asked again: the person takes their time over a question, and the agents work on.
            moving.no_open_work(at).await?;
            moving.enter(At::GoingBack { why: Back::Asked })?;
            moving.back(Back::Asked).await
        }
        At::Panes | At::Written | At::HubMoving | At::HubMoved | At::HostMoving | At::HostMoved
            if answers.no_service =>
        {
            if at != At::Panes {
                moving.no_open_work(at).await?;
                moving.enter(At::GoingBack { why: Back::Failed })?;
                moving.back(Back::Failed).await?;
            }
            Ok(())
        }
        At::Panes | At::Written | At::HubMoving | At::HubMoved | At::HostMoving | At::HostMoved => {
            lasting(kind)?;
            // Not asked while the hub or the host is on its way: there may be no hub to ask.
            if matches!(at, At::Panes | At::Written | At::HubMoved) {
                moving.no_open_work(at).await?;
            }
            moving.agree(at, answers, person).await?;
            if matches!(at, At::Panes | At::Written | At::HubMoved) {
                moving.no_open_work(at).await?;
            }
            let Err(failed) = moving.forward(at).await else {
                return Ok(());
            };
            say(note(format!("the move failed, going back: {failed:#}")));
            moving.enter(At::GoingBack { why: Back::Failed })?;
            moving.back(Back::Failed).await?;
            Err(failed)
        }
        At::Services | At::Removing => Ok(()),
    }
}

impl<'a> Move<'a> {
    async fn look(
        ctx: &'a Ctx,
        dir: &'a Path,
        kind: MuxKind,
        answers: &Answers,
        attempt: u32,
    ) -> Result<Move<'a>> {
        let url = ctx.cli.hub.clone().unwrap_or_default();
        if !local(&url) {
            return Err(Halt::failed(
                format!("the hub at {url} runs on another machine; nothing was changed"),
                "move it there",
            ));
        }
        let port = reqwest::Url::parse(&url)?.port_or_known_default();
        let listen = format!("127.0.0.1:{}", port.unwrap_or(HUB_PORT));
        let mut made = Made::load(&ctx.paths.dir)?;
        // The record of the panes names none once an older `setup --remove` has emptied it.
        let session = session_of(dir, answers, &made, None, kind, &ctx.cli.instance);
        let (mux, socket) = multiplexer(ctx, kind, &session, &mut made).await?;
        let path = match run::services(&ctx.paths.dir)?.path {
            p if p.is_empty() => units::login_path().0,
            p => p,
        };
        let herdr = socket.as_ref().map(|s| s.to_string_lossy().into_owned());
        let mut args = vec!["host", "--session", &session];
        if let Some(s) = &herdr {
            args.extend(["--herdr-socket", s]);
        }
        let hub = own_unit(ctx, &path, "hub", &["hub", "--listen", &listen])?;
        let host = own_unit(ctx, &path, "host", &args)?;
        let tmux = match kind {
            MuxKind::Tmux => Some(tmux_unit(ctx, &path, &session)?),
            _ => None,
        };
        Ok(Move {
            ctx,
            dir,
            kind,
            panes: Panes {
                mux,
                made,
                data_dir: ctx.paths.dir.clone(),
                session,
                socket,
                services: Some(path),
            },
            attempt,
            hub,
            host,
            tmux,
            listen,
        })
    }

    fn enter(&self, at: At) -> Result<()> {
        run::enter(&self.ctx.paths.dir, self.attempt, at)
    }

    async fn no_open_work(&self, at: At) -> Result<()> {
        coordinator_stays(&self.ctx.paths.dir)?;
        let Some(known) = state(self.ctx).await else {
            // A move that was broken off may have left no hub, after a restart for one: only
            // finishing it brings one back.
            if !needs_hub(at) {
                return Ok(());
            }
            return Err(Halt::failed(
                "the hub does not answer, so whether something is on its way is not known; \
                 nothing was changed",
                "run `agent-fleet setup` first, then this again",
            ));
        };
        let open = open_work(&known, &self.ctx.host_name());
        if !open.is_empty() {
            return Err(Halt::failed(
                format!(
                    "something is on its way: {}; nothing was changed",
                    open.join(", ")
                ),
                "wait until it is done, and run this again",
            ));
        }
        Ok(())
    }

    /// The process `setup` started in `role`'s pane, while it runs there.
    async fn in_pane(&self, role: Role) -> Result<Option<Proven>> {
        let Some(pane) = self.panes.made.pane(role) else {
            return Ok(None);
        };
        let now = read(&self.panes.mux, &pane.pane).await?;
        Ok(match stands(pane, now.as_ref()) {
            Stands::Running => pane.program,
            _ => None,
        })
    }

    /// Asks once, naming all that will happen. A yes of an earlier run holds for the same units
    /// and no new process.
    async fn agree(&mut self, at: At, answers: &Answers, person: bool) -> Result<()> {
        let data = &self.ctx.paths.dir;
        let instance = &self.ctx.cli.instance;
        let back = at == At::Services;
        let mut consent = Consent::default();
        let mut panes = Vec::new();
        for unit in [Some(&self.hub), Some(&self.host), self.tmux.as_ref()]
            .into_iter()
            .flatten()
        {
            let name = service_unit::name(instance, unit.role);
            consent.units.insert(name, units::text(instance, unit)?);
        }
        let mut differs = Vec::new();
        let mut terminal = Vec::new();
        for (role, unit) in [(Role::Hub, &self.hub), (Role::Host, &self.host)] {
            let process = match back {
                true => {
                    units::main_pid(&service_unit::name(instance, unit.role))?.and_then(Proven::of)
                }
                false => self.in_pane(role).await?,
            };
            let Some(process) = process else {
                if at == At::Panes {
                    return Err(Halt::failed(
                        format!(
                            "setup did not start the {} that runs; nothing was changed",
                            role.name()
                        ),
                        "end it where you started it, run `agent-fleet setup`, then this again",
                    ));
                }
                continue;
            };
            consent.processes.push((role, process));
            if !back {
                panes.push(role);
                let service = service_env(units::manager_env(), &unit.env);
                match role {
                    // The host shuts its variables to others (hostseal) and stays unread. What
                    // git, gh and the agents read is what this terminal has.
                    Role::Host => {
                        let here: Vec<(String, String)> = std::env::vars_os()
                            .filter_map(|(k, v)| {
                                Some((k.into_string().ok()?, v.into_string().ok()?))
                            })
                            .collect();
                        terminal = differing(&here, &service);
                    }
                    _ => differs = differing(&environment(process.pid), &service),
                }
            }
        }
        let unreadable = match back {
            true => Vec::new(),
            false => self.unreadable()?,
        };
        if run::consent(data)?.is_some_and(|said| said.holds(&consent)) {
            return Ok(());
        }
        let lines = match back {
            true => way_back(&consent),
            false => Ask {
                consent: &consent,
                panes: &panes,
                linger: units::lingers() != Some(true),
                differs: &differs,
                terminal: &terminal,
                unreadable: &unreadable,
            }
            .lines(),
        };
        for line in &lines {
            println!("{line}");
        }
        let flagged = answers.agreed.contains(&Agreed::Services)
            && (unreadable.is_empty() || answers.agreed.contains(&Agreed::Unreadable));
        let yes = flagged || (person && ask("Shall this be done (yes/no)", "no")? == "yes");
        if !yes {
            let words = match unreadable.is_empty() {
                true => "--agreed services",
                false => "--agreed services --agreed unreadable",
            };
            let flag = if back { "--no-service" } else { "--service" };
            return Err(Halt::person(
                "this needs your yes; nothing was changed",
                named(&format!("say yes with `agent-fleet setup {flag} {words}`")),
            ));
        }
        run::say_yes(data, consent)
    }

    /// The connected repositories a service could not read with what its unit gives it. A missing
    /// `gh` sign-in refuses.
    fn unreadable(&self) -> Result<Vec<String>> {
        let mut env = units::manager_env();
        env.extend(self.host.env.clone());
        let can = |program: &str, args: &[&str], cwd: &Path| -> Result<bool> {
            let path = self.panes.services.as_deref().unwrap_or_default();
            let mut c = Command::new(units::program(path, program)?);
            c.args(args)
                .current_dir(cwd)
                .env_clear()
                .envs(env.iter().map(|(k, v)| (k, v)))
                .env("GIT_TERMINAL_PROMPT", "0");
            Ok(kill::limited_sync(c, READ_WAIT).is_ok_and(|o| o.status.success()))
        };
        let repos = fleet_config::registered(self.dir)?;
        if !crate::forge::no_connected_repo_on_github()
            && !can("gh", &["auth", "status"], self.dir)?
        {
            return Err(Halt::person(
                "a service would not be signed in to GitHub; nothing was changed",
                "run `gh auth login`, then this again",
            ));
        }
        let mut unreadable = Vec::new();
        for (slug, checkout) in repos {
            if !can(
                "git",
                &["ls-remote", "--quiet", "origin", "HEAD"],
                &checkout,
            )? {
                unreadable.push(slug);
            }
        }
        Ok(unreadable)
    }

    async fn forward(&mut self, from: At) -> Result<()> {
        let data = self.ctx.paths.dir.clone();
        let instance = self.ctx.cli.instance.clone();
        if from == At::Panes {
            self.enter(At::Written)?;
        }
        let path = self.panes.services.clone().unwrap_or_default();
        run::change_services(&data, |s| s.path = path)?;
        if matches!(from, At::Panes | At::Written) {
            // Enabled and started once: skipped while the panes' server answers, and from now
            // what starts the server after a restart of the computer.
            if let Some(tmux) = &self.tmux {
                units::start(&data, &instance, tmux)?;
                say(good("tmux's server is a service"));
            }
            if units::lingers() == Some(false) {
                run::note_lingered(&data)?;
            }
            units::linger(&data, say)?;
            self.enter(At::HubMoving)?;
        }
        if matches!(from, At::Panes | At::Written | At::HubMoving) {
            self.move_hub().await?;
            self.enter(At::HubMoved)?;
        } else {
            self.prove_hub(None).await?;
        }
        if matches!(from, At::HostMoving | At::HostMoved) {
            if from == At::HostMoving {
                self.move_host().await?;
                self.enter(At::HostMoved)?;
            } else {
                self.prove_host(None, &[]).await?;
            }
        } else {
            self.enter(At::HostMoving)?;
            self.move_host().await?;
            self.enter(At::HostMoved)?;
        }
        // Both services are proven: a pane that cannot be closed undoes nothing.
        if let Err(e) = self.close_panes().await {
            say(note(format!(
                "the hub and the host are services; their panes are not closed yet ({e:#}): \
                 run `agent-fleet setup` again"
            )));
            return Ok(());
        }
        self.enter(At::Services)?;
        say(good("the hub and the host are services"));
        say_limits(self.ctx);
        println!(
            "{}",
            named(&format!(
                "What they say: `journalctl --user -u {}` and `-u {}`.",
                service_unit::name(&instance, "hub"),
                service_unit::name(&instance, "host")
            ))
        );
        println!(
            "{}",
            named(
                "Before you go back to an older version of agent-fleet, run `agent-fleet setup \
                 --no-service`: an older `setup` does not know these services."
            )
        );
        Ok(())
    }

    /// Interrupts what `setup` started in `role`'s pane, and waits for it to be gone. What else
    /// sits in the pane by now is left alone.
    async fn end_in_pane(&self, role: Role) -> Result<()> {
        let Some(process) = self.in_pane(role).await? else {
            return Ok(());
        };
        let pane = self.panes.made.pane(role).map(|p| p.pane.clone());
        herdr_call(
            &self.panes.mux,
            "pane.send_keys",
            json!({ "pane_id": pane, "keys": ["ctrl+c"] }),
        )
        .await?;
        let gone = until(END_WAIT, async || (!process.alive()).then_some(())).await;
        if gone.is_none() {
            bail!("the {} still runs after it was interrupted", role.name());
        }
        Ok(())
    }

    async fn move_hub(&mut self) -> Result<()> {
        let last = state(self.ctx).await.and_then(|s| s.last);
        self.end_in_pane(Role::Hub).await?;
        let name = service_unit::name(&self.ctx.cli.instance, "hub");
        // A service of an earlier try may hold the port already.
        if units::main_pid(&name)?.is_none() && !self.port_frees().await {
            bail!("something else holds {}", self.listen);
        }
        units::start(&self.ctx.paths.dir, &self.ctx.cli.instance, &self.hub)?;
        self.prove_hub(last).await?;
        say(good("the hub is a service"));
        Ok(())
    }

    async fn port_frees(&self) -> bool {
        until(END_WAIT, async || {
            std::net::TcpListener::bind(&self.listen).ok().map(drop)
        })
        .await
        .is_some()
    }

    /// The service's process is the same after [`proof`] as before it.
    async fn stays(&self, role: &str) -> Result<()> {
        let name = service_unit::name(&self.ctx.cli.instance, role);
        let Some(pid) = units::main_pid(&name)? else {
            bail!("{name} does not run");
        };
        tokio::time::sleep(proof()).await;
        if units::main_pid(&name)? != Some(pid) {
            bail!("{name} did not stay up: `journalctl --user -u {name}` says why");
        }
        Ok(())
    }

    /// The hub's service answers with at least the events there were, and stays.
    async fn prove_hub(&self, last: Option<String>) -> Result<()> {
        let up = until(HUB_WAIT, async || {
            state(self.ctx).await.filter(|s| s.last >= last).map(drop)
        })
        .await;
        if up.is_none() {
            bail!("the hub's service does not answer with the fleet's log");
        }
        self.stays("hub").await?;
        if !matches!(hub_says(self.ctx).await, HubSays::State(_)) {
            bail!("the hub's service stopped answering");
        }
        Ok(())
    }

    fn agents_here(&self, known: &State) -> Vec<String> {
        let host = self.ctx.host_name();
        let here = known.agents.iter().filter(|(_, a)| a.host == host);
        here.map(|(id, _)| id.clone()).collect()
    }

    /// The agents of this host, each with the process of its program.
    async fn agents_running(&self) -> Result<Vec<(String, Proven)>> {
        let Some(known) = state(self.ctx).await else {
            return Ok(Vec::new());
        };
        let mut running = Vec::new();
        for id in self.agents_here(&known) {
            let Some(agent) = known.agents.get(&id) else {
                continue;
            };
            let Some(pane) = &agent.pane else {
                continue;
            };
            let Some(now) = read(&self.panes.mux, pane).await? else {
                continue;
            };
            let kind = agent.kind.as_deref().and_then(Program::of);
            let child = kind.and_then(|p| child_named(&now, p.process));
            // A program the multiplexer runs as the pane itself has nothing under it.
            let own = now.shell.filter(|_| now.under.is_empty());
            if let Some(process) = child.or(own).or_else(|| now.under.first().copied()) {
                running.push((id, process));
            }
        }
        Ok(running)
    }

    /// Before the host in its pane is interrupted, which would cut off what it has on its way:
    /// waits for that to end, and fails when it does not.
    async fn work_ends(&self) -> Result<()> {
        if self.in_pane(Role::Host).await?.is_none() {
            return Ok(());
        }
        let host = self.ctx.host_name();
        let mut open = vec!["not known, the hub does not answer".to_string()];
        let mut said = false;
        let ended = until(WORK_WAIT, async || {
            open = open_work(&state(self.ctx).await?, &host);
            if !open.is_empty() && !said {
                said = true;
                say(pending(format!(
                    "waiting for what is on its way: {}",
                    open.join(", ")
                )));
            }
            open.is_empty().then_some(())
        })
        .await;
        if ended.is_none() {
            bail!("something is still on its way: {}", open.join(", "));
        }
        Ok(())
    }

    async fn move_host(&mut self) -> Result<()> {
        // A gap of a moment stays between this look and the interrupt.
        self.work_ends().await?;
        let agents = self.agents_running().await?;
        self.end_in_pane(Role::Host).await?;
        let name = service_unit::name(&self.ctx.cli.instance, "host");
        let data = &self.ctx.paths.dir;
        // A held lock proves a host: one that is not the service's is someone's, and stays.
        if units::main_pid(&name)?.is_none() && host_runs(data)? {
            bail!("a host of this fleet still runs, and setup did not start it");
        }
        let since = Utc::now();
        units::start(data, &self.ctx.cli.instance, &self.host)?;
        self.prove_host(Some(since), &agents).await?;
        say(good("the host is a service"));
        Ok(())
    }

    /// The host's service holds the host's lock and has reported, later than `since` when it was
    /// just started; every agent of `agents` is still there.
    async fn prove_host(
        &self,
        since: Option<DateTime<Utc>>,
        agents: &[(String, Proven)],
    ) -> Result<()> {
        let since = since.unwrap_or_else(|| Utc::now() - crate::state::HOST_DOWN_AFTER);
        let up = until(REPORT_WAIT, async || {
            let reported = reported(self.ctx).await.filter(|ts| *ts > since)?;
            host_runs(&self.ctx.paths.dir).ok()?.then_some(reported)
        })
        .await;
        if up.is_none() {
            bail!("the host's service has not reported");
        }
        self.stays("host").await?;
        let Some(known) = state(self.ctx).await else {
            bail!("the hub stopped answering");
        };
        let now = self.agents_here(&known);
        if let Some(gone) = lost(agents, &now) {
            bail!("{gone} is gone since the host moved, and its program still runs");
        }
        Ok(())
    }

    /// Closes the two panes, each only while its shell runs nothing.
    async fn close_panes(&self) -> Result<()> {
        for role in [Role::Host, Role::Hub] {
            let Some(pane) = self.panes.made.pane(role) else {
                continue;
            };
            match stands(pane, read(&self.panes.mux, &pane.pane).await?.as_ref()) {
                Stands::Idle => close(&self.panes.mux, pane, || {}).await?,
                Stands::Gone => {}
                Stands::Running | Stands::Changed => say(note(format!(
                    "left the {}'s pane: something else runs in it",
                    role.name()
                ))),
            }
        }
        Ok(())
    }

    /// The host in its pane has reported, later than `since`.
    async fn host_back(&self, since: DateTime<Utc>) -> Result<()> {
        let up = until(REPORT_WAIT, async || {
            reported(self.ctx).await.filter(|ts| *ts > since).map(drop)
        })
        .await;
        if up.is_none() {
            bail!("the host is not up in its pane; run `agent-fleet setup` again");
        }
        say(good("the host runs in its pane again"));
        Ok(())
    }

    /// Back into panes: each service is proved gone before its command is typed. tmux's server
    /// is never stopped.
    async fn back(&mut self, why: Back) -> Result<()> {
        let data = self.ctx.paths.dir.clone();
        let instance = self.ctx.cli.instance.clone();
        let home =
            std::env::var_os("HOME").map_or_else(|| self.dir.into(), std::path::PathBuf::from);
        // When the host was started with no hub to report to: heard once the hub is up.
        let mut unheard = None;
        for role in [Role::Host, Role::Hub] {
            let name = service_unit::name(&instance, role.name());
            // Asked before the service goes: without an answer nothing is taken away.
            let process = units::main_pid(&name)?.and_then(Proven::of);
            units::retire(&data, &instance, role.name())?;
            if let Some(process) = process
                && until(END_WAIT, async || (!process.alive()).then_some(()))
                    .await
                    .is_none()
            {
                bail!("{name} still runs after it was stopped; run `agent-fleet setup` again");
            }
            if self.in_pane(role).await?.is_some() {
                continue;
            }
            let free = match role {
                Role::Hub => self.port_frees().await,
                _ => !host_runs(&data)?,
            };
            if !free {
                match role {
                    Role::Hub => bail!(
                        "{} is taken by a program setup did not start, a hub or another one: \
                         end it, then run `agent-fleet setup` again",
                        self.listen
                    ),
                    _ => bail!("a host still runs that setup did not start"),
                }
            }
            let unit = match role {
                Role::Hub => &self.hub,
                _ => &self.host,
            };
            let args: Vec<&str> = pane_args(&unit.command, &instance);
            let line = command_line(self.ctx, &args)?;
            let since = Utc::now();
            self.panes.start(role, &home, &[line]).await?;
            self.panes.note_program(role, &exe_name()?).await?;
            match role {
                Role::Hub => {
                    let up = until(HUB_WAIT, async || state(self.ctx).await.map(drop)).await;
                    if up.is_none() {
                        bail!("the hub is not up in its pane; run `agent-fleet setup` again");
                    }
                    say(good("the hub runs in its pane again"));
                }
                // After a restart there may be none: the move had not made the hub's service.
                _ if state(self.ctx).await.is_none() => unheard = Some(since),
                _ => self.host_back(since).await?,
            }
        }
        if let Some(since) = unheard {
            self.host_back(since).await?;
        }
        if self.kind == MuxKind::Tmux {
            units::retire(&data, &instance, "tmux")?;
        }
        // Only what this move turned on: an earlier one's, or the person's own, stays.
        if why == Back::Failed && run::consent(&data)?.is_some_and(|said| said.lingered) {
            units::unlinger(&data, &instance, say)?;
        }
        self.enter(At::Panes)?;
        say_limits(self.ctx);
        if why == Back::Asked && units::lingers() != Some(false) {
            match units::holds_lingering(&instance) {
                Some(line) => say(note(line)),
                None => println!(
                    "Your services still start with the computer: `loginctl disable-linger` \
                     turns it off."
                ),
            }
        }
        Ok(())
    }
}

/// Whether nothing is started from `at` without a hub to ask what is on its way. Past `Panes`
/// none is ever refused: after a restart, or a unit that failed, only going on or back brings one.
fn needs_hub(at: At) -> bool {
    at == At::Panes
}

/// An agent of `before` that is no longer listed although its program still runs: one that
/// ended by itself meanwhile is not the move's doing.
fn lost<'a>(before: &'a [(String, Proven)], now: &[String]) -> Option<&'a str> {
    let gone = |(id, process): &&(String, Proven)| !now.contains(id) && process.alive();
    before.iter().find(gone).map(|(id, _)| id.as_str())
}

/// A unit's command as a pane's line takes it: without the program and the instance, which the
/// line names itself.
fn pane_args<'a>(command: &'a [String], instance: &str) -> Vec<&'a str> {
    let skip = if instance == DEFAULT_INSTANCE { 1 } else { 3 };
    command.iter().skip(skip).map(String::as_str).collect()
}

/// What the way back would do.
fn way_back(consent: &Consent) -> Vec<String> {
    let mut lines = vec!["The hub and the host move back into panes:".to_string()];
    for name in consent.units.keys() {
        lines.push(format!("  {name} is taken away"));
    }
    for (role, process) in &consent.processes {
        let (role, pid) = (role.name(), process.pid);
        lines.push(format!("  the {role}'s service (pid {pid}) is stopped"));
    }
    lines.push("No agent is ended or started again.".to_string());
    lines
}

/// The variables of a running process.
fn environment(pid: u32) -> Vec<(String, String)> {
    let all = platform::environ(pid).unwrap_or_default();
    all.split(|b| *b == 0)
        .filter_map(|v| std::str::from_utf8(v).ok()?.split_once('='))
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect()
}

/// What a service gets: the manager's variables, then its unit's over them.
fn service_env(
    manager: Vec<(String, String)>,
    unit: &[(String, String)],
) -> BTreeMap<String, String> {
    manager.into_iter().chain(unit.iter().cloned()).collect()
}

/// Whether a variable can change what the hub, the host, `git`, `gh` or an agent's program does.
/// A person cannot judge every name of a shell, so only these are named.
fn matters(name: &str) -> bool {
    const NAMES: [&str; 8] = [
        "PATH",
        "HOME",
        "SSH_AUTH_SOCK",
        "XDG_CONFIG_HOME",
        "GIT_SSH",
        "GIT_SSH_COMMAND",
        "SSL_CERT_FILE",
        "NODE_EXTRA_CA_CERTS",
    ];
    const ENDS: [&str; 6] = [
        "_TOKEN",
        "_API_KEY",
        "_BASE_URL",
        "_CONFIG_DIR",
        "_PROXY",
        "_proxy",
    ];
    NAMES.contains(&name)
        || name.starts_with("AGENT_FLEET_")
        || ENDS.iter().any(|end| name.ends_with(end))
        || crate::program::all()
            .iter()
            .any(|p| p.start.home.is_some_and(|(var, _)| var == name))
}

/// Until when an unanswered spawn is on its way, `None` once it no longer is. A start that a
/// restart cut off is answered only [`CUTOFF_MIN_AGE`] after it, and until then the host may
/// still undo it; a request nobody started lives [`REQUEST_MAX_AGE`].
fn spawn_holds_until(spawn: &Spawn, now: DateTime<Utc>) -> Option<DateTime<Utc>> {
    let until = match spawn.start() {
        Some(start) => start.at + CUTOFF_MIN_AGE,
        None => spawn.since + REQUEST_MAX_AGE,
    };
    (now <= until).then_some(until)
}

/// The host carries out a coordinator's move between a pane and a chat, and a move into or out
/// of services replaces the host: not while the coordinator is on its way. A chat that sits
/// stays where it is.
fn coordinator_stays(data: &Path) -> Result<()> {
    use crate::seat::{At, Read, Seat};
    match crate::seat::read(data) {
        Read::Missing
        | Read::Seat(Seat {
            at: At::Home | At::Seated { .. },
            ..
        }) => Ok(()),
        Read::Seat(_) => Err(Halt::failed(
            "the coordinator is being moved between a pane and a chat; nothing was changed",
            "wait until it is there, and run this again",
        )),
        Read::Unreadable(why) => Err(Halt::failed(
            format!("{why}: nothing was changed"),
            "a newer agent-fleet may have written it: see `agent-fleet doctor`",
        )),
    }
}

/// What is on its way on `host` that a gap with no hub or no host could break, one line each. A
/// move and the way back start only with none.
fn open_work(state: &State, host: &str) -> Vec<String> {
    let mut open = Vec::new();
    let now = Utc::now();
    for spawn in state.spawns.values() {
        if spawn.request.host == host
            && spawn.answered().is_none()
            && let Some(until) = spawn_holds_until(spawn, now)
        {
            open.push(format!(
                "a spawn of {} (until {} at the latest)",
                spawn.request.agent,
                until.format("%H:%M UTC")
            ));
        }
    }
    for retire in state.retires.values() {
        if retire.request.host == host && retire.open() {
            open.push(format!("a retire of {}", retire.request.agent));
        }
    }
    for restart in state.restarts.values() {
        if restart.request.host == host && restart.result.is_none() {
            open.push(format!("a restart of {}", restart.request.agent));
        }
    }
    for merge in state.merges.values() {
        if merge.request.host == host && merge.result.is_none() {
            open.push("a merge".to_string());
        }
    }
    for batch in state.batches.values() {
        if !matches!(batch.phase, BatchPhase::Done | BatchPhase::Stopped { .. }) {
            open.push(format!("a batch merge of {}", batch.repo));
        }
    }
    for update in state.updates.values() {
        let asked = update.host.as_deref().is_none_or(|h| h == host);
        if asked && matches!(update.results.get(host), None | Some(HostUpdate::Asked)) {
            open.push("a self-update".to_string());
        }
    }
    open
}

/// The names, and never a value, of the variables [`matters`] that `has` sets and the service
/// does not get, or gets otherwise.
fn differing(has: &[(String, String)], service: &BTreeMap<String, String>) -> Vec<String> {
    let names: BTreeSet<&String> = has
        .iter()
        .filter(|(k, v)| matters(k) && service.get(k) != Some(v))
        .map(|(k, _)| k)
        .collect();
    names.into_iter().cloned().collect()
}

/// What a move would do, as the one question before it says it.
struct Ask<'a> {
    consent: &'a Consent,
    /// The panes that close.
    panes: &'a [Role],
    /// Lingering is off, and the move turns it on.
    linger: bool,
    /// Names only, of what the running hub has: [`differing`].
    differs: &'a [String],
    /// The same of the terminal `setup` runs in.
    terminal: &'a [String],
    /// Repositories a service could not read.
    unreadable: &'a [String],
}

impl Ask<'_> {
    /// The lines above the yes or no.
    fn lines(&self) -> Vec<String> {
        let mut lines = vec!["The hub and the host move into services:".to_string()];
        for name in self.consent.units.keys() {
            lines.push(format!("  {name} is made, and starts with the computer"));
        }
        for (role, process) in &self.consent.processes {
            let (role, pid) = (role.name(), process.pid);
            lines.push(format!("  the {role} that runs now (pid {pid}) is stopped"));
        }
        for role in self.panes {
            lines.push(format!("  the {}'s pane is closed", role.name()));
        }
        if self.linger {
            lines.push(
                "  lingering is turned on: your services, other ones too, start with the computer"
                    .to_string(),
            );
        }
        for (of, names) in [
            ("the running hub", self.differs),
            ("this terminal", self.terminal),
        ] {
            if !names.is_empty() {
                lines.push(format!(
                    "  set in {of}; not set, or set otherwise, in the service: {}",
                    names.join(", ")
                ));
            }
        }
        if !self.differs.is_empty() || !self.terminal.is_empty() {
            // Never tmux's: a restart of that one ends every agent.
            let units: Vec<&str> = self
                .consent
                .units
                .keys()
                .filter(|u| u.ends_with("-hub.service") || u.ends_with("-host.service"))
                .map(String::as_str)
                .collect();
            lines.push(format!(
                "  nothing is needed unless the fleet relies on one; to give it to the hub or the \
                 host, after the move: `systemctl --user edit` their unit ({}), `[Service]`, \
                 `Environment=NAME=value`, then `systemctl --user restart` it (no agent ends with it)",
                units.join(", ")
            ));
        }
        for repo in self.unreadable {
            lines.push(format!(
                "  a service cannot read {repo}: the host could then not fetch it"
            ));
        }
        lines.push(format!("  {}", units::MANAGER_ENDS));
        lines.push("No agent is ended or started again.".to_string());
        lines
    }
}

#[cfg(test)]
mod tests {
    /// #2227: a service move replaces the host, which carries out the coordinator's move.
    #[test]
    fn no_service_move_while_the_coordinator_is_on_its_way() {
        let dir = tempfile::tempdir().unwrap();
        super::coordinator_stays(dir.path()).unwrap();
        let seat = |state: &str| {
            let json = format!(
                r#"{{"version":1,"attempt":"a","state":"{state}","session":"s",
                    "program":"claude","url":"http://127.0.0.1:1","token_file":"/none",
                    "thread":"mcp:chat"}}"#
            );
            std::fs::write(crate::seat::path(dir.path()), json).unwrap();
            super::coordinator_stays(dir.path())
        };
        seat("seated").unwrap();
        for on_its_way in ["agreed", "old_ended", "returning"] {
            assert!(seat(on_its_way).is_err(), "{on_its_way}");
        }
        std::fs::write(crate::seat::path(dir.path()), "{").unwrap();
        assert!(super::coordinator_stays(dir.path()).is_err());
    }

    use super::*;
    use crate::event::{Actor, ActorKind, Envelope, Known, RetireRequested, SpawnStarted};
    use crate::state::Retire;

    fn retire(host: &str) -> Retire {
        let request = RetireRequested {
            agent: format!("agent:{host}/s/a"),
            host: host.into(),
            decide: None,
            rule: None,
            replace_lead: None,
        };
        Retire::requested(
            request,
            "host:h".into(),
            "p".into(),
            chrono::Utc::now(),
            None,
        )
    }

    #[test]
    fn only_work_still_open_on_this_host_holds_a_move() {
        let mut state = State::default();
        assert!(open_work(&state, "h").is_empty());
        state.retires.insert("1".into(), retire("elsewhere"));
        let done = retire("h").answered(crate::event::RetireOutcome::Retired);
        state.retires.insert("2".into(), done);
        assert!(open_work(&state, "h").is_empty());
        state.retires.insert("3".into(), retire("h"));
        assert_eq!(open_work(&state, "h"), ["a retire of agent:h/s/a"]);
    }

    #[test]
    fn the_question_names_everything_the_move_does() {
        let started = chrono::DateTime::from_timestamp(1, 0).unwrap();
        let consent = Consent {
            lingered: false,
            units: [("agent-fleet-hub.service".to_string(), String::new())].into(),
            processes: vec![(Role::Hub, Proven { pid: 7, started })],
        };
        let mut ask = Ask {
            consent: &consent,
            panes: &[Role::Hub],
            linger: false,
            differs: &[],
            terminal: &[],
            unreadable: &[],
        };
        let plain = ask.lines().join("\n");
        assert!(plain.contains("agent-fleet-hub.service is made"), "{plain}");
        assert!(plain.contains("(pid 7) is stopped"), "{plain}");
        assert!(plain.contains("the hub's pane is closed"), "{plain}");
        assert!(!plain.contains("lingering") && !plain.contains("set in"));
        let (differs, unreadable) = (vec!["B".to_string()], vec!["o/r".to_string()]);
        (ask.linger, ask.differs, ask.unreadable) = (true, &differs, &unreadable);
        ask.terminal = &differs;
        let all = ask.lines().join("\n");
        for said in [
            "lingering is turned on",
            "set in the running hub; not set, or set otherwise, in the service: B",
            "systemctl --user edit",
            "cannot read o/r",
            "set in this terminal; not set, or set otherwise, in the service: B",
        ] {
            assert!(all.contains(said), "{said}: {all}");
        }
    }

    #[test]
    fn a_move_on_its_way_is_finished_with_no_hub() {
        assert!(needs_hub(At::Panes));
        for at in [At::Written, At::HubMoved, At::HostMoved, At::Services] {
            assert!(!needs_hub(at), "{at:?}");
        }
    }

    #[test]
    fn only_an_agent_whose_program_still_runs_counts_as_lost() {
        let here = Proven::of(std::process::id()).unwrap();
        let ended = Proven {
            started: chrono::DateTime::from_timestamp(1, 0).unwrap(),
            ..here
        };
        let before = [("a".to_string(), ended), ("b".to_string(), here)];
        assert_eq!(lost(&before, &["b".to_string()]), None);
        assert_eq!(lost(&before, &[]), Some("b"));
    }

    #[test]
    fn a_pane_gets_the_units_command_without_the_program_and_the_instance() {
        let of = |all: &[&str]| all.iter().map(|a| a.to_string()).collect::<Vec<_>>();
        let plain = of(&["/x/agent-fleet", "hub", "--listen", "a"]);
        assert_eq!(
            pane_args(&plain, DEFAULT_INSTANCE),
            ["hub", "--listen", "a"]
        );
        let named = of(&[
            "/x/agent-fleet",
            "--instance",
            "host",
            "host",
            "--session",
            "s",
        ]);
        assert_eq!(pane_args(&named, "host"), ["host", "--session", "s"]);
    }

    #[test]
    fn a_spawn_nobody_started_holds_a_move_as_long_as_its_request_lives() {
        let request = serde_json::from_value(serde_json::json!({
            "name": "a", "agent": "agent:h/s/a", "host": "h", "session": "s",
            "repo": "o/r", "branch": "a", "profile": "p", "brief": "b", "why": "w",
        }))
        .unwrap();
        let asked = DateTime::from_timestamp(1_000_000, 0).unwrap();
        let spawn = Spawn::requested(request, "host:h".into(), "p".into(), asked);
        let last = asked + REQUEST_MAX_AGE;
        assert_eq!(spawn_holds_until(&spawn, last), Some(last));
        let after = last + chrono::TimeDelta::seconds(1);
        assert_eq!(spawn_holds_until(&spawn, after), None);
    }

    #[test]
    fn only_variables_that_matter_are_named_and_their_values_are_not() {
        let of = |all: &[(&str, &str)]| -> Vec<(String, String)> {
            all.iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect()
        };
        let here = of(&[
            ("PATH", "/a"),
            ("GH_TOKEN", "secret"),
            ("https_proxy", "p"),
            ("AGENT_FLEET_HOME", "d"),
            ("HOME", "/h"),
            ("TERM", "x"),
            ("LS_COLORS", "y"),
            ("TMUX", "z"),
        ]);
        let service = service_env(
            of(&[("PATH", "/m"), ("HOME", "/h")]),
            &of(&[("PATH", "/a")]),
        );
        assert_eq!(
            differing(&here, &service),
            ["AGENT_FLEET_HOME", "GH_TOKEN", "https_proxy"]
        );
    }

    #[test]
    fn a_started_spawn_holds_a_move_until_the_host_may_give_it_up() {
        let request = serde_json::from_value(serde_json::json!({
            "name": "a", "agent": "agent:h/s/a", "host": "h", "session": "s",
            "repo": "o/r", "branch": "a", "profile": "p", "brief": "b", "why": "w",
        }))
        .unwrap();
        let actor = |kind, id: &str| Actor {
            kind,
            id: id.into(),
        };
        let asked = Envelope::new(
            actor(ActorKind::Agent, "agent:h/s/me"),
            "p",
            Known::SpawnRequested(request),
        );
        let id = asked.id.clone();
        let started = Envelope::new(
            actor(ActorKind::Host, "host:h"),
            "p",
            Known::SpawnStarted(SpawnStarted {
                agent: "agent:h/s/a".into(),
                run: "r".into(),
            }),
        )
        .re(id.clone());
        let last = started.ts + CUTOFF_MIN_AGE;
        let state = State::fold(&[asked.into_event(), started.into_event()]);
        let spawn = &state.spawns[&id];
        assert_eq!(spawn_holds_until(spawn, last), Some(last));
        let after = last + chrono::TimeDelta::seconds(1);
        assert_eq!(spawn_holds_until(spawn, after), None);
    }
}
