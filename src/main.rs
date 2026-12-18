mod adopt;
mod bench;
mod broadcast;
mod cache;
mod chores;
mod cli;
mod client;
mod dev;
mod doctor;
mod event;
mod fleet_config;
mod handoff;
mod heavy;
mod hog;
mod host;
mod hub;
mod idle;
mod idle_state;
mod kill;
mod merge;
mod mux;
mod orphanpr;
mod pane;
mod pr_lifecycle;
mod presence;
mod proof;
mod prs;
mod queued;
mod quota;
mod retire;
mod retire_state;
mod review;
mod rotate;
mod run_mode;
mod scan;
mod scorecard;
mod setup;
mod signal;
mod slow;
mod spawn;
mod stall;
mod state;
mod stats;
mod store;
mod stuck;
mod sweep;
mod tell;
mod tick;
mod tmpdir;
mod transcripts;
mod tree;
mod tui;
mod ui;
mod update;
mod wakes;
mod watch;
mod worktree;

use std::collections::BTreeMap;
use std::io::IsTerminal;
use std::net::SocketAddr;
use std::path::PathBuf;

use anyhow::{Context, Result, bail};
use chrono::{DateTime, Utc};
use clap::{CommandFactory, FromArgMatches, Parser, Subcommand};
use serde_json::json;

use cli::coordinator::machine_config;
use cli::ctx::{Ctx, host_name, open_board, read_token, short};
use cli::{
    ApiCmd, AskCmd, Cli, Cmd, CoordinatorCmd, DepCmd, HookCmd, RepoCmd, ResourceCmd, TaskCmd,
};
use client::{Client, Paths, Sent};
use event::*;
use state::State;
use store::Store;

/// `tui --all` refuses what pins one hub, token, data or config dir (`pinned`: the env vars for
/// the last two): each instance uses its own, and a command the screen runs would inherit them and
/// go to the wrong instance.
fn refuse_pinned(cli: &Cli, pinned: bool) -> Result<()> {
    if cli.hub.is_some() || cli.token_file.is_some() || pinned {
        bail!(
            "tui --all reads each instance's own hub, token and config: unset --hub/AGENT_FLEET_HUB, --token-file/AGENT_FLEET_TOKEN_FILE, AGENT_FLEET_HOME and AGENT_FLEET_CONFIG_DIR"
        );
    }
    Ok(())
}

/// `tui --all`: a context for each instance under `base`, each with its own data dir, so its own
/// hub, token and replica, and the command line's other flags.
fn every_instance(matches: &clap::ArgMatches, base: &std::path::Path) -> Result<Vec<Ctx>> {
    Paths::instances_in(base)
        .into_iter()
        .map(|(name, _)| {
            let mut cli = Cli::from_arg_matches(matches)?;
            (cli.instance, cli.hub, cli.token_file) = (name.clone(), None, None);
            let dir = client::instance_dir(base, &name);
            Ok(Ctx {
                cli,
                paths: Paths { dir },
            })
        })
        .collect()
}

#[tokio::main]
async fn main() -> Result<()> {
    let matches = Cli::command().get_matches();
    let mut cli = Cli::from_arg_matches(&matches).unwrap_or_else(|e| e.exit());
    if matches.value_source("instance") == Some(clap::parser::ValueSource::DefaultValue)
        && let Ok(session) = std::env::var("HERDR_SESSION")
        && let Ok(base) = Paths::base()
        && let Some(name) = client::session_instance(&base, &session)
    {
        cli.instance = name;
    }
    if let Cmd::Api {
        cmd: ApiCmd::Schema,
    } = cli.cmd
    {
        println!("{}", serde_json::to_string_pretty(&api_schema())?);
        return Ok(());
    }
    if let Cmd::Hook { cmd } = &cli.cmd {
        // A hook must never break the program it wraps: every error is swallowed inside, and
        // the bash guard and the wrapped status line run even when the instance directory
        // cannot be made.
        let paths = Paths::from_env(&cli.instance).ok();
        match cmd {
            HookCmd::Bash => {
                let mut input = String::new();
                std::io::Read::read_to_string(&mut std::io::stdin(), &mut input)?;
                if let Some(msg) = kill::hook(&input) {
                    eprintln!("{msg}");
                    std::process::exit(2);
                }
                // A pane in the repository's own checkout — a lead's, by default — shares it
                // with the deployed binary and every in-place agent: nothing in it moves HEAD.
                // The pane lookup runs only when a move was found, so plain calls pay nothing.
                if let Some(msg) = kill::checkout_guard(&input).await {
                    eprintln!("{msg}");
                    std::process::exit(2);
                }
                if let Some((w, agent, pane)) = kill::herdr_hook(&input).await {
                    eprintln!("{}", kill::pane_refusal(&w, &agent, &pane));
                    if let Some(paths) = &paths {
                        let body = Known::PaneRefused(PaneRefused {
                            host: host_name(&cli),
                            pane,
                            agent,
                            command: w.cmd.chars().take(300).collect(),
                        });
                        signal::log(
                            paths,
                            cli.hub.as_deref(),
                            cli.token_file.as_deref(),
                            &cli.project,
                            &host_name(&cli),
                            body,
                        )
                        .await;
                    }
                    std::process::exit(2);
                }
            }
            HookCmd::Statusline { cmd } => {
                quota::statusline(
                    cmd,
                    paths.as_ref(),
                    cli.hub.as_deref(),
                    cli.token_file.as_deref(),
                    &cli.project,
                    &host_name(&cli),
                )
                .await;
                // Exit without the runtime's teardown: a lookup stuck on a blocking thread
                // (a hung DNS) would hold the process past the hook's budget.
                std::process::exit(0);
            }
            HookCmd::Signal { .. } => {
                let mut input = String::new();
                let _ = std::io::Read::read_to_string(&mut std::io::stdin(), &mut input);
                if let Some(paths) = &paths {
                    signal::hook(
                        paths,
                        cli.hub.as_deref(),
                        cli.token_file.as_deref(),
                        &cli.project,
                        &host_name(&cli),
                        &input,
                    )
                    .await;
                }
                std::process::exit(0);
            }
            HookCmd::Unread { .. } => {
                let mut input = String::new();
                let _ = std::io::Read::read_to_string(&mut std::io::stdin(), &mut input);
                if let Some(paths) = &paths
                    && let Some(out) = signal::unread_hook(
                        paths,
                        cli.hub.as_deref(),
                        cli.token_file.as_deref(),
                        &cli.project,
                        &host_name(&cli),
                        &input,
                        |k| std::env::var(k).ok(),
                    )
                    .await
                {
                    let _ = std::io::Write::write_all(
                        &mut std::io::stdout().lock(),
                        format!("{out}\n").as_bytes(),
                    );
                }
                std::process::exit(0);
            }
            HookCmd::Mail { .. } => {
                let mut input = String::new();
                let _ = std::io::Read::read_to_string(&mut std::io::stdin(), &mut input);
                if let Some(paths) = &paths
                    && let Some(out) = host::mail_hook(paths, |k| std::env::var(k).ok()).await
                {
                    // A closed stdout must not panic the hook: exit 0 whatever happens.
                    let _ = std::io::Write::write_all(
                        &mut std::io::stdout().lock(),
                        format!("{out}\n").as_bytes(),
                    );
                }
                std::process::exit(0);
            }
        }
        return Ok(());
    }
    if let Cmd::Init | Cmd::Coordinator { cmd: None, .. } = &cli.cmd {
        return machine_config(&cli.cmd, &cli.instance);
    }
    if let Cmd::Repo {
        cmd: RepoCmd::Add { .. } | RepoCmd::Ls,
    } = &cli.cmd
    {
        return machine_config(&cli.cmd, &cli.instance);
    }
    if let Cmd::Dev { cmd } = &cli.cmd
        && !matches!(
            cmd,
            dev::Cmd::Ls { .. } | dev::Cmd::Clean { .. } | dev::Cmd::Agents | dev::Cmd::Prs
        )
    {
        return dev::run(cmd).await;
    }
    if let Cmd::Tui { all: true } = cli.cmd {
        let pinned = ["AGENT_FLEET_HOME", "AGENT_FLEET_CONFIG_DIR"]
            .iter()
            .any(|v| std::env::var_os(v).is_some());
        refuse_pinned(&cli, pinned)?;
        // No data dir is made for the instance it runs under: one that does not exist would
        // then be listed. It starts on that instance when it is listed, else on the first.
        let fleets = every_instance(&matches, &Paths::base()?)?;
        let on = fleets.iter().position(|c| c.cli.instance == cli.instance);
        return tui::run(&fleets, on.unwrap_or(0)).await;
    }
    let ctx = Ctx {
        paths: Paths::from_env(&cli.instance)?,
        cli,
    };
    let now = Utc::now();
    match &ctx.cli.cmd {
        Cmd::Api { .. }
        | Cmd::Init
        | Cmd::Coordinator { cmd: None, .. }
        | Cmd::Repo {
            cmd: RepoCmd::Add { .. } | RepoCmd::Ls,
        } => unreachable!(),
        Cmd::Repo {
            cmd: RepoCmd::Rm { .. },
        } => return cli::tasks::rm_repo(&ctx).await,
        Cmd::Coordinator {
            cmd: Some(CoordinatorCmd::Rotate { .. }),
            ..
        } => return cli::coordinator::rotate(&ctx, now).await,
        Cmd::Coordinator {
            cmd: Some(CoordinatorCmd::Tick { .. }),
            ..
        } => return cli::coordinator::tick(&ctx).await,
        Cmd::Hub { listen, db, check } => {
            if *check {
                let db = db.clone().unwrap_or_else(|| ctx.paths.hub_db());
                println!("ok: {} events", hub::check(&db, &ctx.paths.hub_tokens())?);
                return Ok(());
            }
            let token_file = ctx
                .cli
                .token_file
                .clone()
                .unwrap_or_else(|| ctx.paths.token());
            let token = client::read_or_create_token(&token_file)?;
            let tokens = hub::Tokens::load(token, &ctx.paths.hub_tokens())?;
            let db = db.clone().unwrap_or_else(|| ctx.paths.hub_db());
            // A broken fleet.toml never keeps the hub down: the switch is off then.
            let open_asks = match spawn::machine_dir(&ctx.cli.instance)
                .map(|d| setup::hub_config(&d))
                .transpose()
            {
                Ok(c) => c.is_some_and(|c| c.open_asks),
                Err(e) => {
                    eprintln!("agent-fleet hub: [hub]: {e:#}; not opening asks in the browser");
                    false
                }
            };
            hub::serve(listen, &db, &ctx.paths.hub_file(), tokens, open_asks).await?;
        }
        Cmd::MintToken { scope, out } => {
            hub::mint(&ctx.paths.hub_tokens(), scope, out)?;
            eprintln!(
                "wrote a {scope} token to {}; restart the hub to accept it",
                out.display()
            );
        }
        Cmd::Host {
            herdr_socket,
            session,
            repos,
            locks,
            stall_min,
            waiting_min,
            stuck_act,
        } => {
            let config_dir = spawn::machine_dir(&ctx.cli.instance);
            let kind = match &config_dir {
                Some(d) => setup::mux_kind(d)?,
                None => setup::MuxKind::Herdr,
            };
            // A `[heavy]` section makes the machine's heavy queue a lock the host reports on:
            // the board shows its holder and its waiters with no extra wiring. It is read
            // from the root config dir — the one machine-wide place every instance shares,
            // as `run --heavy` reads it.
            let mut lock_dirs = locks.clone();
            if let Some(d) = spawn::machine_dir(crate::client::DEFAULT_INSTANCE)
                && setup::heavy_config(&d)?.is_some()
            {
                let dir =
                    crate::heavy::dir(&crate::heavy::data_root(&ctx.paths.dir, &ctx.cli.instance));
                if !lock_dirs
                    .iter()
                    .any(|(n, l)| n == crate::heavy::HEAVY || l == &dir)
                {
                    lock_dirs.push((crate::heavy::HEAVY.to_string(), dir));
                }
            }
            let cfg = host::Config {
                host: ctx.host_name(),
                session: session.clone(),
                mux: mux::for_host(kind, herdr_socket.clone(), &ctx.cli.instance, session)?,
                replica: ctx.paths.replica(),
                data_dir: ctx.paths.dir.clone(),
                repos: repos
                    .iter()
                    .map(|(_, d)| d.to_string_lossy().into_owned())
                    .collect(),
                checkouts: repos
                    .iter()
                    .filter_map(|(slug, d)| {
                        slug.clone()
                            .or_else(|| spawn::slug_of(d))
                            .map(|s| (s, d.clone()))
                    })
                    .collect(),
                config_dir,
                locks: lock_dirs,
                stall_min: *stall_min,
                waiting_min: *waiting_min,
                stuck_act: *stuck_act,
            };
            host::run(cfg, ctx.client()?).await?;
        }
        Cmd::Tui { all: false } => tui::run(std::slice::from_ref(&ctx), 0).await?,
        Cmd::Tui { all: true } => unreachable!("runs before the context"),
        Cmd::Dev { cmd } => {
            let s = match ctx.snapshot_state().await {
                Ok((s, note)) => {
                    if let Some(note) = note {
                        eprintln!("agent-fleet: {note}");
                    }
                    s
                }
                // No hub and no replica: no fleet here, so no fleet agent to keep a worktree for.
                Err(e) => {
                    eprintln!("agent-fleet: no fleet state, agents unknown: {e:#}");
                    State::default()
                }
            };
            let registered = match spawn::machine_dir(&ctx.cli.instance) {
                Some(d) => setup::registered(&d)?,
                None => Default::default(),
            };
            let cwd = std::env::current_dir()?;
            let here: Option<PathBuf> = scan::repo_of(&cwd.to_string_lossy()).await.map(Into::into);
            let host = ctx.host_name();
            let colour = std::io::stdout().is_terminal();
            match cmd {
                dev::Cmd::Ls { repo } | dev::Cmd::Clean { repo, .. } => {
                    let (clean, execute) = match cmd {
                        dev::Cmd::Clean { execute, .. } => (true, *execute),
                        _ => (false, false),
                    };
                    let repos = worktree::repos(registered, &s, &host, here, repo.as_deref())?;
                    print!("{}", worktree::run(&ctx, &repos, &s, clean, execute).await);
                }
                dev::Cmd::Agents => {
                    let Some(repo) = here else {
                        bail!("not in a git checkout");
                    };
                    let slug = spawn::slug_of(&repo).ok_or_else(|| {
                        anyhow::anyhow!("{} has no origin remote", repo.display())
                    })?;
                    let prs = prs::open_prs(&slug, false).unwrap_or_else(|e| {
                        eprintln!("agent-fleet: gh failed, PRs unknown: {e:#}");
                        Vec::new()
                    });
                    let repo = repo.to_string_lossy();
                    print!(
                        "{}",
                        prs::agents(&s, &host, &repo, &prs, &dev::slots()?, colour)
                    );
                }
                dev::Cmd::Prs => {
                    let repos: Vec<_> = worktree::repos(registered, &s, &host, here, None)?
                        .into_iter()
                        .map(|(slug, dir)| {
                            let prs = prs::open_prs(&slug, true);
                            (slug, dir, prs)
                        })
                        .collect();
                    print!("{}", prs::prs(&s, &host, &repos, colour));
                }
                _ => unreachable!("dev::run runs the rest"),
            }
        }
        Cmd::Instances => {
            for (name, hub) in Paths::instances()? {
                let mark = if name == ctx.cli.instance { "*" } else { " " };
                println!("{mark} {name:<20} {hub}");
            }
        }
        Cmd::Ps => {
            let checkouts = spawn::machine_dir(&ctx.cli.instance)
                .and_then(|d| setup::registered(&d).ok())
                .unwrap_or_default();
            let mut s = ctx.state().await?;
            s.context = rotate::context_sizes(&s, &ctx.host_name(), &ctx.paths.dir, now);
            // Detached jobs beyond the records: the reparented roots this host's
            // attribution gives to a live agent show under their owner too (#449).
            let host = ctx.host_name();
            let mut roots: Vec<ui::DetachedRoot> = Vec::new();
            {
                let procs = scan::Procs::read();
                let up: std::collections::HashSet<String> = s.agents.keys().cloned().collect();
                let trees: Vec<(String, String)> = s
                    .assigned_worktree_details(&host)
                    .into_iter()
                    .filter(|a| !a.in_place)
                    .filter_map(|a| a.worktree.map(|w| (scan::real(&w), a.agent)))
                    .collect();
                let attrib = scan::Attrib::of(&s, &host, &procs, trees, scan::env_mark);
                let recorded: std::collections::HashSet<u32> =
                    s.detached.values().map(|d| d.pid).collect();
                for (pid, agent) in scan::live_owned_roots(&procs, &attrib, &up) {
                    if recorded.contains(&pid) {
                        continue;
                    }
                    let p = &procs.0[&pid];
                    roots.push(ui::DetachedRoot {
                        host: host.clone(),
                        pid,
                        cmd: p.args.clone().unwrap_or_else(|| p.name.clone()),
                        agent,
                        since: p.started,
                    });
                }
            }
            print!("{}", ui::ps_in(&s, now, &checkouts, &roots))
        }
        Cmd::SelfUpdate => {
            let s = ctx.client()?.state().await?;
            // Up = a `host.health` in the last 3 minutes; they report every minute.
            let hosts: Vec<String> = s
                .hosts
                .iter()
                .filter(|(_, h)| now - h.ts < chrono::Duration::minutes(3))
                .map(|(name, _)| name.clone())
                .collect();
            if hosts.is_empty() {
                bail!("no host has reported in the last 3 minutes");
            }
            let body = Known::UpdateRequested(UpdateRequested::default());
            // `update.requested` lists `host` as its writer; that is a schema rule, not access
            // control (one shared token, actors name themselves). The request makes every host
            // rebuild and restart.
            let by = Actor {
                kind: ActorKind::Host,
                id: format!("host:{}", ctx.host_name()),
            };
            let id = ctx.write(Envelope::new(by, &ctx.cli.project, body)).await?;
            let waited = update::wait(&ctx.client()?, &id, &hosts).await;
            // The build this host now runs must be the one this shell's PATH finds (#332): also
            // when another host refused, and best effort, so a hub hiccup changes no outcome.
            if let Ok(s) = ctx.client()?.state().await
                && let Some(commit) = s
                    .hosts
                    .get(&ctx.host_name())
                    .and_then(|h| h.commit.as_deref())
                && let Some(w) = update::path_check(commit).await
            {
                eprintln!("\nWARNING: {}: {w}", ctx.host_name());
            }
            waited?;
        }
        Cmd::Sweep { .. } => return cli::teardown::sweep(&ctx, now).await,
        Cmd::Digest => {
            let state = ctx.client()?.state().await?;
            println!(
                "{}",
                crate::slow::digest(&state, chrono::Utc::now(), &|_| {
                    crate::slow::Config::default()
                })
            );
        }
        Cmd::Stats {
            wakes: Some(db),
            from: Some(from),
            to: Some(to),
            digest_sec,
            json,
            ..
        } => {
            let events = store::Store::open_readonly(db)?.all()?;
            let w = wakes::count(
                &events,
                *from,
                *to,
                chrono::Duration::seconds(*digest_sec as i64),
            );
            if *json {
                println!("{}", serde_json::to_string_pretty(&w)?);
            } else {
                print!("{}", wakes::render(&w, *from, *to));
            }
        }
        Cmd::Stats {
            since,
            by,
            log,
            json,
            ..
        } => {
            let client = ctx.client()?;
            if *log {
                let v = client.stats(since.unwrap_or(24 * 3600)).await?;
                if *json {
                    println!("{}", serde_json::to_string_pretty(&v)?);
                } else {
                    print!("{}", ui::stats(&v)?);
                }
            } else {
                let window = chrono::Duration::seconds(since.unwrap_or(14 * 86400));
                let card = scorecard::compute(&client.all_events().await?, now, window, *by);
                if *json {
                    println!("{}", serde_json::to_string_pretty(&card)?);
                } else {
                    print!("{}", scorecard::render(&card));
                }
            }
        }
        Cmd::Proc { pid } => {
            let (verdict, detail) = if scan::alive(*pid) {
                let started = scan::Procs::read().0.get(pid).and_then(|p| p.started);
                watch::verdict_of(&ctx.state().await?, &ctx.host_name(), *pid, started, now)
            } else {
                ("gone", None)
            };
            println!(
                "{verdict}{}",
                detail.map(|d| format!(": {d}")).unwrap_or_default()
            );
        }
        Cmd::Rename { agent, new_name } => {
            if let Some(why) = spawn::name_problem(new_name) {
                bail!(why);
            }
            // Decided against the hub's present and refused there, never spooled.
            let client = ctx.client()?;
            let state = client.state().await?;
            let from = if agent.starts_with("agent:") {
                state
                    .renamed_to(agent)
                    .cloned()
                    .unwrap_or_else(|| agent.clone())
            } else {
                up_named(&state, agent)?
            };
            let Some(pane) = state.agents.get(&from).and_then(|a| a.pane.clone()) else {
                bail!("{from} is not up in a pane (see `agent-fleet ps`)");
            };
            let base = from.rsplit_once('/').map_or("", |(b, _)| b);
            let to = format!("{base}/{new_name}");
            let body = Known::AgentRenamed(event::AgentRenamed {
                agent: to.clone(),
                pane: pane.clone(),
                from: Some(from.clone()),
                rule: state::RENAME.into(),
            });
            client
                .write_unspooled(&Envelope::new(ctx.me().await?, &ctx.cli.project, body))
                .await?;
            println!(
                "renamed {from} to {to}; its host renames herdr pane {pane} within a tick. The old name still reaches it. Its worktree and branch keep their names."
            );
        }
        Cmd::Adopt { pane, name } => {
            let (Some(sock), Ok(session)) = (
                std::env::var_os("HERDR_SOCKET_PATH").map(mux::Mux::herdr),
                std::env::var("HERDR_SESSION"),
            ) else {
                bail!("run adopt in a herdr pane: HERDR_SOCKET_PATH and HERDR_SESSION are unset");
            };
            let state = ctx.state().await?;
            let host_name = ctx.host_name();
            let plan = adopt::plan(&state, &host_name, &session, pane, name)
                .map_err(anyhow::Error::msg)?;
            let got = host::herdr_call(&sock, "agent.get", json!({ "target": pane })).await?;
            if host::running_agent(&got).is_none() {
                bail!("pane {pane} holds no agent herdr knows");
            }
            host::herdr_call(
                &sock,
                "agent.rename",
                json!({ "target": pane, "name": name }),
            )
            .await?;
            let body = Known::AgentRenamed(event::AgentRenamed {
                agent: plan.agent.clone(),
                pane: pane.clone(),
                from: plan.from,
                rule: "adopt".into(),
            });
            ctx.write(Envelope::new(ctx.me().await?, &ctx.cli.project, body))
                .await?;
            println!(
                "adopted {pane} as {}; its host registers it within a tick if the hub got the event (check: agent-fleet ps; if the hub was down more than 10 min, run adopt again)",
                plan.agent
            );
        }
        Cmd::Doctor { json, apply } => {
            let state = ctx.state().await?;
            // The `worktree.procs` records are already vetted at publish: a pid a live
            // agent still owns was never recorded as killable (#449).
            let mut state = state;
            state.context = rotate::context_sizes(&state, &ctx.host_name(), &ctx.paths.dir, now);
            let mut f = doctor::findings(&state, now);
            if let Some(t) = spawn::machine_dir(&ctx.cli.instance)
                .and_then(|d| setup::coordinator_rotate_at_tokens(&d).ok().flatten())
            {
                f.extend(doctor::context_findings(&state, t));
            }
            if let Some(base) = tmpdir::base() {
                f.extend(doctor::tmp_findings(&state, &ctx.host_name(), &base));
            }
            f.extend(doctor::target_findings(
                &state,
                &ctx.host_name(),
                doctor::TARGET_MAX,
            ));
            if let Some(root) = cache::root() {
                if *apply {
                    f.extend(doctor::cache_apply(&state, &ctx.host_name(), &root).await);
                } else {
                    f.extend(
                        doctor::cache_findings(&state, &ctx.host_name(), &root)
                            .into_iter()
                            .map(|mut x| {
                                x.detail += "; --apply removes it when unused";
                                x
                            }),
                    );
                }
            }
            let extra = doctor::extra_findings(&state, &ctx.host_name());
            let seen: std::collections::HashSet<String> =
                f.iter().map(|x| x.subject.clone()).collect();
            f.extend(extra.into_iter().filter(|x| !seen.contains(&x.subject)));
            // A live agent's marked process must never read ORPHAN: if one slipped a proof,
            // the finding says "fleet bug" and offers no kill (#449).
            doctor::self_check(&state, &ctx.host_name(), &mut f);
            if let Some(home) = std::env::var_os("HOME") {
                f.extend(doctor::devin_hooks(
                    &state,
                    &ctx.host_name(),
                    std::path::Path::new(&home),
                ));
            }
            // Only from inside a herdr pane: that session's herdr is the one to compare with.
            if let (Some(sock), Ok(session)) = (
                std::env::var_os("HERDR_SOCKET_PATH").map(PathBuf::from),
                std::env::var("HERDR_SESSION"),
            ) && let Ok(list) =
                host::herdr_call(&mux::Mux::herdr(sock), "agent.list", json!({})).await
            {
                let panes: Vec<(String, Option<String>)> = list["agents"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|a| {
                        Some((
                            a["pane_id"].as_str()?.to_string(),
                            a["name"].as_str().map(str::to_string),
                        ))
                    })
                    .collect();
                f.extend(doctor::unknown_panes(
                    &state,
                    &ctx.host_name(),
                    &session,
                    &panes,
                ));
                f.extend(doctor::name_mismatches(
                    &state,
                    &ctx.host_name(),
                    &session,
                    &panes,
                ));
            }
            if let Some(commit) = state
                .hosts
                .get(&ctx.host_name())
                .and_then(|h| h.commit.as_deref())
                && let Some(w) = update::path_check(commit).await
            {
                f.push(doctor::Finding {
                    kind: "path",
                    subject: format!("{}:PATH", ctx.host_name()),
                    detail: w,
                });
            }
            let (cfg, cfg_err) =
                match orphanpr::config(std::path::Path::new("."), &ctx.cli.instance) {
                    Ok(c) => (c.unwrap_or_default(), None),
                    Err(e) => (Default::default(), Some(format!("{e:#}"))),
                };
            let gh = std::env::var("AGENT_FLEET_GH").unwrap_or_else(|_| "gh".into());
            let (orphans, errs) = orphanpr::scan(&gh, &state, &cfg, now).await;
            for o in &orphans {
                let key = format!("{}#{}", o.repo, o.number);
                let mut detail = o.detail.clone();
                if *apply {
                    detail += &match &o.action {
                        orphanpr::OrphanPr::Closing { .. } => {
                            // The scan's `state` is stale by the close; it re-reads
                            // live branches on a fresh fold.
                            orphanpr::close_note(&gh, || ctx.state(), o).await
                        }
                        orphanpr::OrphanPr::Reported(why) => {
                            format!("; {why}{}", tell_root(&ctx, &state, &key, &o.detail).await)
                        }
                    };
                } else {
                    detail += &match &o.action {
                        orphanpr::OrphanPr::Closing { .. } => "; --apply closes it".to_string(),
                        orphanpr::OrphanPr::Reported(why) => format!("; {why}"),
                    };
                }
                f.push(doctor::Finding {
                    kind: "orphan-pr",
                    subject: key,
                    detail,
                });
            }
            for (repo, e) in errs {
                f.push(doctor::Finding {
                    kind: "orphan-pr",
                    subject: repo,
                    detail: format!("could not read: {e}"),
                });
            }
            if let Some(e) = cfg_err {
                f.push(doctor::Finding {
                    kind: "orphan-pr",
                    subject: "fleet.toml".into(),
                    detail: format!("orphan PRs not checked: {e}"),
                });
            }
            if *json {
                println!("{}", serde_json::to_string_pretty(&f)?);
            } else {
                print!("{}", ui::doctor(&f));
            }
        }
        Cmd::Migrate { .. } => return cli::tasks::migrate(&ctx).await,
        Cmd::Bench {
            events,
            concurrency,
        } => print!("{}", bench::run(*events, *concurrency).await?),
        Cmd::State { .. } => println!("{}", serde_json::to_string_pretty(&ctx.state().await?)?),
        Cmd::Ui { text: true, .. } => print!("{}", ui::board(&ctx.state().await?, now)),
        Cmd::Ui { url, .. } => {
            let hub = tui::Fleet::hub(&ctx);
            if *url {
                println!("{hub}/");
            } else {
                open_board(&hub, &read_token(&ctx)?)?;
            }
        }
        Cmd::Task { .. } => return cli::tasks::task(&ctx, now).await,
        Cmd::Dep { .. } => return cli::tasks::dep(&ctx).await,
        Cmd::Block { .. } => return cli::tasks::block(&ctx).await,
        Cmd::Hook { .. } => unreachable!("handled before the context"),
        Cmd::Kill { .. } => return cli::kill::run(&ctx, now).await,
        Cmd::Keep { .. } => return cli::teardown::keep(&ctx, now).await,
        Cmd::Run { heavy, detach, cmd } => {
            use std::os::unix::process::CommandExt;
            let (prog, args) = cmd
                .split_first()
                .context("agent-fleet run -- <command> [args…]")?;
            // `--heavy` queues on the machine's `[heavy]` rule; with no section set it runs at
            // once. The queue dir sits at the data root, shared by every instance here — so
            // the section is read from the root config dir, not this instance's: an
            // instance without it would queue marks nobody else's waiters could see.
            let heavy_rule = if *heavy {
                match spawn::machine_dir(crate::client::DEFAULT_INSTANCE) {
                    Some(d) => setup::heavy_config(&d)?,
                    None => None,
                }
            } else {
                None
            };
            // `admit`/`release` take the data root; they reach `<root>/heavy` themselves.
            let queue = || crate::heavy::data_root(&ctx.paths.dir, &ctx.cli.instance);
            // A `--heavy` inside an admitted job (a gate script's `cargo test`) runs at once:
            // queued, it would wait for the job it is part of, which waits for it.
            let heavy_rule = match heavy_rule {
                Some(_)
                    if std::env::var(crate::heavy::ENV)
                        .is_ok_and(|t| crate::heavy::inside(&queue(), &t).unwrap_or(false)) =>
                {
                    // Detached, it would outlive its parent's seat: a second heavy job
                    // running unseen.
                    if *detach {
                        bail!(
                            "agent-fleet run --heavy --detach inside a heavy job: a detached \
                             job would outlive this job's seat; run it in the foreground"
                        );
                    }
                    None
                }
                r => r,
            };
            // The admitted job's processes carry the token its running mark records.
            let token = ulid::Ulid::new().to_string();
            if !*detach {
                // Foreground: `exec` the command after admission — inherited stdio, the
                // command's own exit code. The job's mark is this process's pid.
                let mut c = std::process::Command::new(prog);
                if let Some(rule) = &heavy_rule {
                    let scope = crate::heavy::scope(cmd);
                    let cwd = std::env::current_dir()?;
                    let mut register = || Ok(std::process::id());
                    crate::heavy::admit(
                        &queue(),
                        rule,
                        &scope,
                        cwd.to_string_lossy().as_ref(),
                        &token,
                        &crate::heavy::measure,
                        &mut register,
                    )?;
                    c.env(crate::heavy::ENV, &token);
                }
                let e = c.args(args).exec();
                return Err(anyhow::Error::from(e).context(format!("run {prog}")));
            }
            let actor = ctx.me().await?;
            if actor.kind != ActorKind::Agent {
                bail!("agent-fleet run --detach: only an agent may record a detached job");
            }
            // The log file's name wants the child's pid: open a temporary one, rename after
            // the spawn.
            let dir = ctx.paths.dir.join("run");
            std::fs::create_dir_all(&dir)?;
            let tmp = dir.join(format!(".tmp-{}", ulid::Ulid::new()));
            let out = std::fs::File::create(&tmp)?;
            let err = out.try_clone()?;
            let mut c = std::process::Command::new(prog);
            // Its own session, so its own process group too (pid == pgid == sid): the session
            // is the job's subtree alone, never the caller's terminal or pane (#470). No
            // stdin, output to the log. The job mark is `AGENT_FLEET_JOB` —
            // `AGENT_FLEET_AGENT` is a CLI identity and attributes nobody.
            // SAFETY: setsid is async-signal-safe and touches no memory of this process.
            unsafe {
                c.pre_exec(|| {
                    if libc::setsid() < 0 {
                        return Err(std::io::Error::last_os_error());
                    }
                    Ok(())
                });
            }
            c.args(args)
                .env("AGENT_FLEET_JOB", &actor.id)
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::from(out))
                .stderr(std::process::Stdio::from(err));
            // A job that is stopped because its record failed also gives its queue seat back.
            let unseat = |pid: u32| {
                if heavy_rule.is_some() {
                    let _ = crate::heavy::release(&queue(), pid);
                }
            };
            // --heavy: the spawn itself runs inside the admission, so the grant and the seat
            // are one locked step and no second job can slip between them.
            if heavy_rule.is_some() {
                c.env(crate::heavy::ENV, &token);
            }
            let mut spawn_it = || {
                c.spawn()
                    .map(|child| child.id())
                    .with_context(|| format!("run {prog}"))
            };
            let pid = match &heavy_rule {
                Some(rule) => {
                    let scope = crate::heavy::scope(cmd);
                    let cwd = std::env::current_dir()?;
                    crate::heavy::admit(
                        &queue(),
                        rule,
                        &scope,
                        cwd.to_string_lossy().as_ref(),
                        &token,
                        &crate::heavy::measure,
                        &mut spawn_it,
                    )?
                }
                None => spawn_it()?,
            };
            let log = dir.join(format!("{pid}.log"));
            let log = std::fs::rename(&tmp, &log).map_or(tmp.clone(), |_| log);
            // The record pins the leader by its start time; a job that died at once — or
            // whose start cannot be read — cannot be attributed and is stopped, not left
            // running as a stray.
            let leader = scan::Procs::read().0.get(&pid).cloned();
            let started = leader.as_ref().and_then(|p| p.started);
            let Some(started) = started else {
                unsafe { libc::kill(-(pid as i32), libc::SIGTERM) };
                unseat(pid);
                bail!("the detached job's start time could not be read; it was stopped");
            };
            let body = Known::ProcessDetached(ProcessDetached {
                host: ctx.host_name(),
                pid,
                agent: actor.id.clone(),
                cmd: Some(cmd.join(" ")),
                started: Some(started),
                // Its own session, which outlives the leader (#470); only when it is one.
                sid: leader.and_then(|p| p.sid).filter(|&s| s == pid),
            });
            if let Err(e) = ctx
                .write(Envelope::new(actor, &ctx.cli.project, body))
                .await
            {
                // Unrecorded it still carries the env marker, but the group must not run on
                // without its handle: stop it.
                unsafe { libc::kill(-(pid as i32), libc::SIGTERM) };
                unseat(pid);
                return Err(e.context("proc.detached not written; the job was stopped"));
            }
            println!("detached {pid} (group {pid}): {}", cmd.join(" "));
            println!("log: {}", log.display());
        }
        Cmd::Resource { cmd } => {
            let (name, host, resources, max, until) = match cmd {
                ResourceCmd::Limit {
                    name,
                    resources,
                    max,
                    until,
                    host,
                } => (name, host, resources.clone(), *max, *until),
                ResourceCmd::Unlimit { name, host } => (name, host, Vec::new(), 0, None),
            };
            let body = Known::ResourceLimit(ResourceLimit {
                host: host.clone().unwrap_or_else(|| ctx.host_name()),
                name: name.clone(),
                resources,
                max,
                until,
            });
            let e = Envelope::new(ctx.me().await?, &ctx.cli.project, body);
            ctx.write(e).await?;
        }
        Cmd::Unblock { .. } => return cli::tasks::unblock(&ctx).await,
        Cmd::Ask { .. } => return cli::tasks::ask(&ctx, now).await,
        Cmd::Role {
            agent,
            level,
            lead,
            domain,
            clear,
        } => {
            let id = ctx.role_agent(agent).await?;
            if let (None, false) = (level, clear) {
                print!("{}", ui::role(&ctx.state().await?, &id, now));
                return Ok(());
            }
            let me = ctx.me().await?;
            let data = if *clear {
                AgentRole {
                    agent: id,
                    level: None,
                    lead: None,
                    domain: None,
                }
            } else {
                let level = level.unwrap();
                let lead = if level == Level::RootCoordinator {
                    if lead.is_some() {
                        bail!("a root-coordinator takes no lead; drop --lead");
                    }
                    None
                } else {
                    match lead {
                        Some(l) => Some(ctx.role_agent(l).await?),
                        None if id != me.id => Some(me.id.clone()),
                        None => bail!("who does {id} report to? a {level} needs --lead <agent>"),
                    }
                };
                AgentRole {
                    agent: id,
                    level: Some(level),
                    lead,
                    domain: domain.clone(),
                }
            };
            ctx.write(Envelope::new(me, &ctx.cli.project, Known::AgentRole(data)))
                .await?;
        }
        Cmd::Spawn { .. } => return cli::spawns::spawn(&ctx).await,
        Cmd::Unqueue { .. } => return cli::spawns::unqueue(&ctx).await,
        Cmd::Handoff { .. } => return cli::spawns::handoff(&ctx).await,
        Cmd::Retire { .. } => return cli::teardown::retire(&ctx).await,
        Cmd::Verdict { .. } => return cli::merges::verdict(&ctx).await,
        Cmd::ReviewPosted { .. } => return cli::merges::review_posted(&ctx).await,
        Cmd::Merge { .. } => return cli::merges::merge(&ctx).await,
        Cmd::Read => {
            let me = ctx.me().await?;
            let state = ctx.state().await?;
            let now = chrono::Utc::now();
            let mail = state.unread_for(&me.id, now);
            if mail.is_empty() {
                println!("no unread tells");
            }
            for (id, m) in &mail {
                println!("{}", ui::mail_line(id, m));
            }
            for ack in read_acks(&state, &me, &ctx.cli.project, now) {
                ctx.write(ack).await?;
            }
        }
        Cmd::Sent => {
            let me = ctx.me().await?;
            let state = ctx.state().await?;
            print!("{}", ui::outbox(&state, &me.id, chrono::Utc::now()));
        }
        Cmd::Broadcast {
            all,
            repo,
            holders,
            host,
            leads,
            kind,
            reference,
            text,
        } => {
            let kind = &TellKind::named(kind)
                .map_err(anyhow::Error::msg)?
                .to_string();
            let audience = match (all, repo, holders, host, leads) {
                (true, None, None, None, false) => broadcast::Audience::All,
                (false, Some(r), None, None, false) => broadcast::Audience::Repo(r.clone()),
                (false, None, Some(h), host, false) => broadcast::Audience::Holders {
                    resource: h.clone(),
                    host: host.clone(),
                },
                (false, None, None, Some(h), false) => broadcast::Audience::Host(h.clone()),
                (false, None, None, None, true) => broadcast::Audience::Leads,
                _ => bail!(
                    "name exactly one audience: --all, --repo, --holders [--host], --host or --leads"
                ),
            };
            let (state, replica) = ctx.snapshot_state().await?;
            if let Some(note) = &replica {
                eprintln!("agent-fleet: {note}");
            }
            let me = ctx.me().await?;
            let checkouts = match spawn::machine_dir(&ctx.cli.instance) {
                Some(d) => setup::registered(&d)?,
                None => Default::default(),
            };
            let out = broadcast::resolve(&state, &audience, &me.id, &checkouts);
            if out.to.is_empty() {
                bail!(
                    "nobody to tell: no agent that is up matches {}{}",
                    audience.via(),
                    if out.skipped > 0 {
                        format!(" (skipped {} outside the tree)", out.skipped)
                    } else {
                        String::new()
                    }
                );
            }
            let said = text.join(" ");
            let via = audience.via();
            if me.kind == event::ActorKind::Agent && !broadcast::may_broadcast(&state, &me.id) {
                let Some(ask) =
                    broadcast::forward(&state, &me.id, &via, out.to.len(), kind, reference, &said)
                else {
                    bail!("no lead or coordinator to forward the proposed broadcast to");
                };
                let lead = ask.to.clone();
                ctx.write(Envelope::new(me, &ctx.cli.project, Known::MsgSent(ask)))
                    .await?;
                println!(
                    "not sent: only the coordinator and domain leads broadcast; proposed to {} as an ASK ({} agents, {via})",
                    short(&lead),
                    out.to.len()
                );
                return Ok(());
            }
            let group = ulid::Ulid::new().to_string();
            let letters = broadcast::letters(&out.to, &via, &me.id, kind, reference, &said, &group);
            let total = letters.len();
            let mut failed = Vec::new();
            for m in letters {
                let to = m.to.clone();
                if let Err(e) = ctx
                    .write(Envelope::new(
                        me.clone(),
                        &ctx.cli.project,
                        Known::MsgSent(m),
                    ))
                    .await
                {
                    failed.push(format!("{} ({e:#})", short(&to)));
                }
            }
            if !failed.is_empty() {
                bail!(
                    "broadcast {group}: {}/{total} written; failed: {}",
                    total - failed.len(),
                    failed.join(", ")
                );
            }
            let names = out
                .to
                .iter()
                .map(|a| short(a))
                .collect::<Vec<_>>()
                .join(", ");
            let skipped = if out.skipped == 0 {
                String::new()
            } else {
                format!("; skipped {} outside the tree", out.skipped)
            };
            println!("broadcast {group}: {total} agents ({via}): {names}{skipped}");
        }
        Cmd::Tell {
            agent,
            kind,
            reference,
            text,
            force,
        } => {
            // #456 point 8: only a listed kind goes out, in its wire spelling the fold compares.
            let kind = &TellKind::named(kind)
                .map_err(anyhow::Error::msg)?
                .to_string();
            let (state, replica) = ctx.snapshot_state().await?;
            if let Some(note) = &replica {
                eprintln!("agent-fleet: {note}");
            }
            let mut to = tell_to(&state, agent)?;
            let said = text.join(" ");
            let mut rerouted = false;
            {
                // An agent under a domain lead reports to it, not to the root (#803).
                let me = ctx.me().await?;
                if let Some(lead) =
                    state.lead_route(&me.id, &to, kind, reference, chrono::Utc::now())
                {
                    rerouted = true;
                    eprintln!(
                        "agent-fleet: {kind} goes to your lead {}, not the root (a reply to the root, BLOCKED, ASK, QUESTION and ANSWER still go to the root)",
                        short(&lead)
                    );
                    to = lead;
                }
            }
            {
                let me = ctx.me().await?;
                if me.kind == event::ActorKind::Agent
                    && broadcast::is_loop(
                        &state,
                        &me.id,
                        &to,
                        kind,
                        reference,
                        &said,
                        chrono::Utc::now(),
                    )
                {
                    let n = broadcast::LOOP_LIMIT;
                    match broadcast::loop_forward(
                        &state,
                        &me.id,
                        kind,
                        reference,
                        &said,
                        chrono::Utc::now(),
                    ) {
                        Some(ask) => {
                            let lead = ask.to.clone();
                            ctx.write(Envelope::new(me, &ctx.cli.project, Known::MsgSent(ask)))
                                .await?;
                            println!(
                                "not sent: the same {kind} already went to {n} other agents; forwarded to {} as an ASK",
                                short(&lead)
                            );
                        }
                        None => println!(
                            "not sent: the same {kind} already went to {n} other agents and your lead was told; a broadcast is for them to send"
                        ),
                    }
                    return Ok(());
                }
            }
            let busy = state
                .recipient(&to)
                .and_then(|r| state.agents.get(r))
                .is_some_and(|a| !matches!(a.state, AgentState::Idle | AgentState::Done));
            let recipient_queues = state
                .recipient(&to)
                .and_then(|r| state.agents.get(r))
                .is_some_and(|a| {
                    a.state == AgentState::Working && state::queues_input(a.kind.as_deref())
                });
            let waiting = state.pending_for(&to).0 + 1;
            let me = ctx.me().await?;
            // The replica never sees the acks `read` spooled, so it cannot gate: let it through.
            let gated = if replica.is_some() {
                eprintln!("agent-fleet: unread tells not checked (hub unreachable)");
                Ok(said.clone())
            } else {
                report_text(
                    &state,
                    &me.id,
                    kind,
                    said.clone(),
                    *force,
                    chrono::Utc::now(),
                )
            };
            let text = match gated {
                Ok(t) => t,
                Err(unread) => {
                    eprintln!("{unread}");
                    eprintln!(
                        "agent-fleet: {kind} refused, you have unread tells above; act on them, run `agent-fleet read`, then tell again (emergency: `agent-fleet tell --force <agent> {kind} <ref> <text>`, flag before the text)"
                    );
                    std::process::exit(1);
                }
            };
            if text != said {
                eprintln!("agent-fleet: sent past unread tells (--force)");
            }
            // #456: an ASK or BLOCKED tell to the root or a lead also raises the ask or blocker on
            // its task, before the tell goes out: a failed raise sends nothing, so a retry is safe,
            // and the ask's id goes in the tell for whoever answers it to withdraw.
            let tell_kind = TellKind::parse(&kind.trim().to_ascii_uppercase());
            let mut text = text;
            if matches!(tell_kind, TellKind::Ask | TellKind::Blocked) {
                let ask = tell_kind == TellKind::Ask;
                let raised = match state.tell_raise(
                    &me.id,
                    &to,
                    ask,
                    &ctx.task_id(reference),
                    &said,
                ) {
                    state::TellRaise::NotRaised => None,
                    state::TellRaise::NoTask => {
                        eprintln!(
                            "agent-fleet: {kind} raised nothing: you own no single open task and `{reference}` names none of yours; `agent-fleet ask` or `block` raises it on one"
                        );
                        None
                    }
                    state::TellRaise::Reuse { task, id } => {
                        println!("already open on {task}: {id}; none raised");
                        Some(id)
                    }
                    state::TellRaise::Raise { task } => {
                        let context = Some(format!(
                            "{} tell to {} on {reference}",
                            if ask { "ASK" } else { "BLOCKED" },
                            short(&to)
                        ));
                        let event = if ask {
                            Known::AskRaised(AskRaised {
                                question: said.clone(),
                                options: Vec::new(),
                                recommendation: None,
                                context,
                                cause: None,
                            })
                        } else {
                            Known::BlockerRaised(BlockerRaised {
                                what: said.clone(),
                                owner: Some(to.clone()),
                                unblocks_when: None,
                                pid: None,
                                started: None,
                            })
                        };
                        let raised = ctx.task_event(&task, event).await.map_err(|e| {
                            e.context(format!(
                                "{kind} not sent: raising it on {task} failed; tell again"
                            ))
                        })?;
                        let close = if ask {
                            format!("agent-fleet ask withdraw {raised} --reason <why>")
                        } else {
                            format!("agent-fleet unblock {raised}")
                        };
                        println!("raised on {task}; `{close}` once it clears");
                        Some(raised)
                    }
                };
                if let Some(id) = raised.filter(|_| ask) {
                    text = format!("{text} {}", state::ask_note(&id));
                }
            }
            let text = if rerouted {
                format!("{text} {}", state::REROUTED)
            } else {
                text
            };
            let body = MsgSent {
                to: to.clone(),
                kind: kind.clone(),
                reference: reference.clone(),
                text,
                closes: Vec::new(),
                group: None,
            };
            ctx.write(Envelope::new(me, &ctx.cli.project, Known::MsgSent(body)))
                .await?;
            if busy {
                let how = if recipient_queues {
                    "queued, read at its next tool call (`hook unread`) or turn boundary"
                } else {
                    "delivers at its next tool call (`hook mail`) or when idle"
                };
                println!("queued: {} busy, {how} ({waiting} pending)", short(agent));
            }
        }
    }
    Ok(())
}

/// The text of a report-kind tell `me` sends. With unread tells it is refused (`Err` holds them,
/// one per line) unless `force`, which records them in the text so the lead sees it.
fn report_text(
    s: &State,
    me: &str,
    kind: &str,
    text: String,
    force: bool,
    now: chrono::DateTime<chrono::Utc>,
) -> Result<String, String> {
    let mail = s.unread_for(me, now);
    if !TellKind::parse(&kind.trim().to_ascii_uppercase()).is_report() || mail.is_empty() {
        return Ok(text);
    }
    if !force {
        let lines: Vec<String> = mail.iter().map(|(id, m)| ui::mail_line(id, m)).collect();
        return Err(lines.join("\n"));
    }
    let tells: Vec<String> = mail
        .iter()
        .map(|(_, m)| format!("{} {} from {}", m.kind, m.reference, short(&m.from)))
        .collect();
    let plural = if tells.len() == 1 { "" } else { "s" };
    Ok(format!(
        "{text} [forced past {} unread tell{plural}: {}]",
        tells.len(),
        tells.join(", ")
    ))
}

/// `agent-fleet read`'s acks: one `msg.read` from `me` per tell `unread_for` shows it.
fn read_acks(
    s: &State,
    me: &Actor,
    project: &str,
    now: chrono::DateTime<chrono::Utc>,
) -> Vec<Envelope<Known>> {
    s.unread_for(&me.id, now)
        .into_iter()
        .map(|(id, _)| Envelope::new(me.clone(), project, Known::MsgRead(MsgRead {})).re(id))
        .collect()
}

/// The up agent whose short name is `name`.
fn up_named(s: &State, name: &str) -> Result<String> {
    let found: Vec<&String> = s.agents.keys().filter(|a| short(a) == name).collect();
    match found.as_slice() {
        [one] => Ok((*one).clone()),
        // A name a rename replaced still names its agent (#711).
        [] => match renamed_named(s, name).as_slice() {
            [one] => Ok((*one).clone()),
            [] => bail!("no agent named {name} is up (see `agent-fleet ps`)"),
            many => bail!(
                "{name} was renamed in more than one session: {}",
                many.iter()
                    .map(|s| s.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
        },
        many => bail!(
            "{name} is ambiguous: {}",
            many.iter()
                .map(|s| s.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        ),
    }
}

/// The up agents whose old short name, before a rename, is `name`.
fn renamed_named<'a>(s: &'a State, name: &str) -> Vec<&'a String> {
    s.renamed
        .keys()
        .filter(|old| old.starts_with("agent:") && short(old) == name)
        .filter_map(|old| s.renamed_to(old))
        .filter(|id| s.agents.contains_key(id))
        .collect()
}

/// The `msg.sent.to` of `tell <agent>`: `coordinator` while an up agent holds the role, else an
/// up agent. A message to anyone else would sit undelivered, so it is refused here instead.
fn tell_to(s: &State, agent: &str) -> Result<String> {
    if agent == COORDINATOR {
        if s.coordinator().is_none() {
            bail!(
                "nobody holds the coordinator role: no agent that is up declared root-coordinator (`agent-fleet role me root-coordinator`)"
            );
        }
        return Ok(COORDINATOR.into());
    }
    if !agent.starts_with("agent:") {
        return up_named(s, agent);
    }
    if let Some(now) = s.renamed_to(agent).filter(|id| s.agents.contains_key(id)) {
        return Ok(now.clone());
    }
    if !s.agents.contains_key(agent) {
        bail!("{agent} is not up; nothing would deliver the message (see `agent-fleet ps`)");
    }
    Ok(agent.into())
}

/// One tell to the root coordinator per PR while it is unanswered; the result is a detail suffix.
async fn tell_root(ctx: &Ctx, s: &state::State, key: &str, text: &str) -> String {
    let Some(root) = orphanpr::root_of(s) else {
        return " (no root coordinator to tell)".into();
    };
    if orphanpr::already_told(s, &root, key) {
        return " (coordinator already told)".into();
    }
    let sent = async {
        let body = MsgSent {
            to: root,
            kind: "orphan-pr".into(),
            reference: key.into(),
            text: format!("{key} has no live agent: {text}"),
            closes: Vec::new(),
            group: None,
        };
        ctx.write(Envelope::new(
            ctx.me().await?,
            &ctx.cli.project,
            Known::MsgSent(body),
        ))
        .await
    }
    .await;
    match sent {
        Ok(_) => " (coordinator told)".into(),
        Err(e) => format!(" (tell failed: {e:#})"),
    }
}

/// Writes an executable test script. A child process writes it, never this one: a write
/// descriptor here would be shared by any child another test thread forks meanwhile, and
/// running the script then fails with "Text file busy" (a rename would not help: same inode).
#[cfg(test)]
fn write_script(path: &std::path::Path, body: &str) {
    let ok = std::process::Command::new("sh")
        .args([
            "-c",
            "printf %s \"$1\" > \"$2\" && chmod 755 \"$2\"",
            "sh",
            body,
        ])
        .arg(path)
        .status()
        .unwrap()
        .success();
    assert!(ok, "write {}", path.display());
}

#[cfg(test)]
mod tests {
    use super::*;

    /// #590: worktrees that share one cargo target dir share one test binary, judged fresh by
    /// source mtimes, so `cargo test` in one tree can run a binary another tree built and
    /// report its green. cargo runs unit tests in the package root; a binary built elsewhere
    /// carries that other root.
    #[test]
    fn this_test_binary_was_built_from_this_tree() {
        // The tree that built it may be gone: keep its path, so the message below still prints.
        let built = std::fs::canonicalize(env!("CARGO_MANIFEST_DIR"))
            .unwrap_or_else(|_| PathBuf::from(env!("CARGO_MANIFEST_DIR")));
        let here = std::env::current_dir().unwrap().canonicalize().unwrap();
        assert_eq!(
            built, here,
            "this test binary was built from another checkout: give each worktree its own cargo \
             target dir (#590)"
        );
    }

    /// The principal's test for #126: a busy Claude agent gets a tell; at its next turn `agent-fleet read`
    /// acks it, so it is read and never rung again; one left unacked is due for a retransmit.
    #[test]
    fn a_tell_read_at_the_next_turn_is_acked_and_an_unacked_one_comes_due() {
        let now = chrono::Utc::now();
        let ev = |id: &str, actor: Actor, re: Option<&str>, mins: i64, body| {
            let mut e = Envelope::new(actor, "p", body);
            e.id = id.into();
            e.re = re.map(str::to_string);
            let mut e = e.into_event();
            e.ts = now - chrono::Duration::minutes(mins);
            e
        };
        let agent = |id: &str| Actor {
            kind: ActorKind::Agent,
            id: id.into(),
        };
        let host = Actor {
            kind: ActorKind::Host,
            id: "host:h".into(),
        };
        let b = "agent:h/s/b";
        let tell = |id: &str, mins| {
            ev(
                id,
                agent("agent:h/s/a"),
                None,
                mins,
                Known::MsgSent(MsgSent {
                    to: b.into(),
                    kind: "ASK".into(),
                    reference: "r".into(),
                    text: id.into(),
                    closes: Vec::new(),
                    group: None,
                }),
            )
        };
        // Queued into b's busy pane: delivered, with an ack asked for.
        let delivered = |id: &str, re: &str, mins| {
            ev(
                id,
                host.clone(),
                Some(re),
                mins,
                Known::MsgDelivered(MsgDelivered {
                    to: b.into(),
                    observed: AgentState::Working,
                    rung: None,
                    attempts: Some(1),
                    ack: true,
                    session: None,
                }),
            )
        };
        let mut s = State::fold(&[tell("t1", 20), delivered("d1", "t1", 19)]);
        let acks = read_acks(&s, &agent(b), "p", now);
        assert_eq!(acks.len(), 1);
        assert_eq!(acks[0].re.as_deref(), Some("t1"));
        assert_eq!(acks[0].actor.id, b);
        for a in acks {
            s.apply(&a.into_event());
        }
        assert!(s.unread().is_empty() && s.mail["t1"].ended().is_some());
        assert!(read_acks(&s, &agent(b), "p", now).is_empty(), "read once");
        // Never read: due for a retransmit once its backoff is up.
        s.apply(&tell("t2", 10));
        s.apply(&delivered("d2", "t2", 6));
        let u = &s.unread()["t2"];
        assert!(now - u.delivered >= host::retransmit_after(u.rings));
        // Another agent's read acks nothing of b's.
        assert!(read_acks(&s, &agent("agent:h/s/c"), "p", now).is_empty());
    }

    #[tokio::test]
    async fn tui_all_reads_each_instance_from_its_own_dir_hub_and_token() {
        let base = tempfile::tempdir().unwrap();
        let named = client::instance_dir(base.path(), "side");
        std::fs::create_dir_all(&named).unwrap();
        // Nothing listens on either port: the default has a replica, `side` has none.
        for (dir, hub) in [
            (base.path(), "127.0.0.1:9"),
            (named.as_path(), "127.0.0.1:19"),
        ] {
            std::fs::write(dir.join("hub"), format!("http://{hub}")).unwrap();
            std::fs::write(dir.join("token"), "t").unwrap();
        }
        Store::open(&base.path().join("replica.db")).unwrap();
        // Not instances: a stray file, a name --instance refuses, a second `default`.
        let others = base.path().join("instances");
        std::fs::write(others.join(".DS_Store"), "").unwrap();
        std::fs::create_dir(others.join("not one")).unwrap();
        std::fs::create_dir(others.join("default")).unwrap();
        let matches = Cli::command()
            .try_get_matches_from(["agent-fleet", "--project", "p", "tui", "--all"])
            .unwrap();
        let mut cli = Cli::from_arg_matches(&matches).unwrap();
        (cli.hub, cli.token_file) = (None, None);
        assert!(refuse_pinned(&cli, false).is_ok() && refuse_pinned(&cli, true).is_err());
        cli.hub = Some("http://x".into());
        assert!(refuse_pinned(&cli, false).is_err());
        // Even when the command line names another hub and token, each instance uses its own.
        let matches = Cli::command()
            .try_get_matches_from([
                "agent-fleet",
                "--hub",
                "http://x:1",
                "--token-file",
                "/nope",
                "--project",
                "p",
                "tui",
                "--all",
            ])
            .unwrap();
        let fleets = every_instance(&matches, base.path()).unwrap();
        let names: Vec<&str> = fleets.iter().map(|c| c.cli.instance.as_str()).collect();
        assert_eq!(names, ["default", "side"]);
        assert_eq!(tui::Fleet::hub(&fleets[0]), "http://127.0.0.1:9");
        assert_eq!(tui::Fleet::hub(&fleets[1]), "http://127.0.0.1:19");
        // A command from the screen names its instance and no other instance's hub or token.
        let argv = tui::Fleet::cli(&fleets[1]);
        assert!(
            argv.windows(2).any(|w| w == ["--instance", "side"]),
            "{argv:?}"
        );
        assert!(!argv.iter().any(|a| a == "--hub" || a == "--token-file"));
        // Its hub down, the default falls back to its own replica; `side` has none, so an error.
        let (_, note) = fleets[0].snapshot_state().await.unwrap();
        assert!(note.unwrap().starts_with("hub unreachable"));
        assert!(fleets[1].snapshot_state().await.is_err());
    }

    #[test]
    fn tell_refuses_a_dead_agent_and_an_unheld_coordinator_role() {
        let mut s = State::default();
        let up = |s: &mut State, id: &str| {
            s.agents.insert(
                id.into(),
                state::Agent {
                    life: String::new(),
                    host: "h".into(),
                    kind: None,
                    pane: None,
                    state: AgentState::Idle,
                    since: Utc::now(),
                    worked: None,
                    finished: None,
                    session: String::new(),
                    usage: None,
                },
            );
        };
        let err = |r: Result<String>| r.unwrap_err().to_string();
        assert!(err(tell_to(&s, "agent:h/s/w9:p1")).contains("is not up"));
        assert!(err(tell_to(&s, "w9:p1")).contains("no agent named"));
        assert!(err(tell_to(&s, COORDINATOR)).contains("nobody holds the coordinator role"));
        up(&mut s, "agent:h/s/w1:p1");
        assert_eq!(tell_to(&s, "agent:h/s/w1:p1").unwrap(), "agent:h/s/w1:p1");
        assert_eq!(tell_to(&s, "w1:p1").unwrap(), "agent:h/s/w1:p1");
        s.roles.insert(
            "agent:h/s/w1:p1".into(),
            state::Role {
                level: Level::RootCoordinator,
                lead: None,
                domain: None,
                by: "agent:h/s/w1:p1".into(),
                since: Utc::now(),
            },
        );
        // The role name stays in the message, so delivery follows the role to its holder.
        assert_eq!(tell_to(&s, COORDINATOR).unwrap(), COORDINATOR);
    }

    #[test]
    fn a_tell_to_a_name_a_rename_replaced_goes_to_the_agent_under_its_new_name() {
        let mut s = State::default();
        s.agents.insert(
            "agent:h/s/new-1".into(),
            state::Agent {
                life: String::new(),
                host: "h".into(),
                kind: None,
                pane: Some("w1:p1".into()),
                state: AgentState::Idle,
                since: Utc::now(),
                worked: None,
                finished: None,
                session: String::new(),
                usage: None,
            },
        );
        s.renamed
            .insert("agent:h/s/old-1".into(), "agent:h/s/new-1".into());
        for old in ["old-1", "agent:h/s/old-1", "new-1"] {
            assert_eq!(tell_to(&s, old).unwrap(), "agent:h/s/new-1", "{old}");
        }
    }

    #[test]
    fn a_report_with_unread_tells_is_refused_unless_forced() {
        let mut s = State::default();
        let me = "agent:h/s/dv-1";
        let now = Utc::now();
        let send =
            |s: &State, kind: &str, force| report_text(s, me, kind, "shipped".into(), force, now);
        let mut reports: Vec<&str> = TellKind::NAMED
            .iter()
            .filter(|(k, _)| k.is_report())
            .map(|(_, name)| *name)
            .collect();
        reports.sort_unstable();
        assert_eq!(reports, ["DONE", "MERGED", "READY", "REPORT"]);
        // Clean path: no unread tells.
        for &k in &reports {
            assert_eq!(send(&s, k, false).unwrap(), "shipped");
        }
        s.mail.insert(
            "01A".into(),
            crate::tell::Mail::sent(state::Msg {
                from: "agent:h/s/lead".into(),
                to: me.into(),
                kind: "ASK".into(),
                reference: "o/r#1".into(),
                text: "rebase first".into(),
                since: Utc::now(),
            }),
        );
        for &k in &reports {
            let err = send(&s, k, false).unwrap_err();
            assert!(
                err.contains("rebase first"),
                "{k} lists the unread tell: {err}"
            );
        }
        assert!(
            send(&s, "done", false).is_err(),
            "kind case does not matter"
        );
        assert_eq!(
            send(&s, "OPEN", false).unwrap(),
            "shipped",
            "other kinds pass"
        );
        assert_eq!(
            send(&s, "DONE", true).unwrap(),
            "shipped [forced past 1 unread tell: ASK o/r#1 from lead]"
        );
    }

    /// `--for dv-3956b` resolves like tell's agent names: the up agent's full id; an
    /// unknown or ambiguous short name is refused.
    #[test]
    fn up_named_resolves_a_short_name_to_the_full_id_and_refuses_unknown() {
        let up = |a: &str| {
            Envelope::new(
                Actor {
                    kind: ActorKind::Host,
                    id: "host:h".into(),
                },
                "p",
                Known::AgentUp(AgentUp {
                    agent: a.into(),
                    host: "h".into(),
                    kind: None,
                    state: AgentState::Idle,
                    pane: None,
                }),
            )
            .into_event()
        };
        let mut s = State::default();
        s.apply(&up("agent:h/s/dv-3956b"));
        s.apply(&up("agent:h/s/dv-292"));
        assert_eq!(up_named(&s, "dv-3956b").unwrap(), "agent:h/s/dv-3956b");
        let unknown = up_named(&s, "dv-nope").unwrap_err().to_string();
        assert!(unknown.contains("no agent named dv-nope"), "{unknown}");
        s.apply(&up("agent:h/t/dv-3956b"));
        assert!(
            up_named(&s, "dv-3956b")
                .unwrap_err()
                .to_string()
                .contains("ambiguous")
        );
        // a downed agent is no resolution target
        s.apply(
            &Envelope::new(
                Actor {
                    kind: ActorKind::Host,
                    id: "host:h".into(),
                },
                "p",
                Known::AgentDown(AgentDown {
                    agent: "agent:h/t/dv-3956b".into(),
                    reason: None,
                    session: None,
                }),
            )
            .into_event(),
        );
        assert_eq!(up_named(&s, "dv-3956b").unwrap(), "agent:h/s/dv-3956b");
    }
}
