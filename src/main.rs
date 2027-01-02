// First: its macro is for every module after it.
#[macro_use]
mod said;
/// The watcher of tests/common, for the crate's own tests that start a tmux server.
#[cfg(all(test, unix))]
#[path = "../tests/common/watch.rs"]
#[allow(dead_code)] // The unit tests name less than the binaries of tests/.
mod test_watch;

mod adopt;
mod agent_id;
mod asking;
mod asklog;
mod assess;
mod batch;
mod battery;
mod behind;
mod bench;
mod born;
mod brief;
mod broadcast;
mod cache;
mod chat_folder;
mod checkpoint;
mod chores;
mod ci_mark;
mod ci_time;
mod cleanup_watch;
mod cleared;
mod cli;
mod client;
mod cmdline;
mod comeback;
mod connected;
mod connected_since;
mod context_snapshot;
mod daemon_log;
mod decide;
mod dev;
mod devin;
mod did;
mod doctor;
mod ended;
mod event;
mod files;
mod first_turn;
mod fleet_config;
mod flow;
mod follow;
mod forge;
mod freed;
mod git;
mod goal_stands;
mod guards;
mod handoff;
mod heavy;
mod held;
mod held_checkout;
mod hidden;
mod hog;
mod host;
mod host_loops;
mod host_start;
mod hostseal;
mod hub;
mod hub_file;
mod idle;
mod idle_state;
mod idle_watch;
mod idle_work;
mod issue_list;
mod job;
mod kill;
mod lead_advice;
mod lead_watch;
mod lean;
mod leftovers;
mod limits;
mod load_watch;
mod lock;
mod lockowner;
mod machine_watch;
mod mask;
mod merge;
mod mux;
mod old_trees;
mod orphanpr;
mod ownerless;
#[cfg(test)]
mod page_source;
mod pane;
mod pane_failures;
mod pane_input;
mod pane_keeper;
mod pane_setup;
mod pane_shell;
mod pane_writer;
mod peers;
mod per_pr;
mod platform;
mod pr_lifecycle;
mod presence;
mod prices;
mod priority;
mod program;
mod proof;
mod provider;
mod prs;
mod queued;
mod quiet;
mod quota;
mod quota_pace;
mod recommend;
mod red_main;
mod rejects;
mod release;
mod release_wait;
mod remote_pane;
mod replay;
mod repo_scripts;
mod restart;
mod retire;
mod retire_state;
mod returns;
mod review;
mod right;
mod roles;
mod room;
mod rotate;
mod run_mode;
mod saved;
mod scan;
mod scan_held;
mod scorecard;
mod scratch_files;
mod scratch_host;
mod seat;
mod seat_move;
mod service_unit;
mod setup;
mod shipped;
mod short_cmd;
mod shown;
mod signal;
mod since;
mod slow;
mod spawn;
mod stall;
mod standin;
mod standing;
mod starts;
mod state;
mod stats;
mod store;
mod stuck;
mod sweep;
mod tell;
mod tempscan;
mod tick;
mod tmpdir;
mod tokens;
mod top;
mod transcripts;
mod tree;
mod tree_hook;
mod treelock;
mod tui;
mod typed;
mod ui;
mod update;
mod update_restart;
mod version;
mod wakes;
mod watch;
mod whose;
mod work_ended;
mod work_path;
mod worktree;
mod writers;

use std::collections::BTreeMap;
use std::io::IsTerminal;
use std::net::SocketAddr;
use std::path::PathBuf;

use anyhow::{Context, Result, bail};
use chrono::{DateTime, Utc};
// A test build takes `Cli::command` from `cli.rs`.
#[cfg(not(test))]
use clap::CommandFactory;
use clap::{FromArgMatches, Parser, Subcommand};
use serde_json::json;

use cli::coordinator::machine_config;
use cli::ctx::{Ctx, host_name, short};
use cli::tells::{read_ack, read_acks};
use cli::{
    ApiCmd, AskCmd, Cli, Cmd, CoordinatorCmd, DepCmd, GoalCmd, HookCmd, PrCmd, RepoCmd,
    ResourceCmd, TaskCmd, WorktreeCmd,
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

/// The session `host` runs: the one given, else on a herdr machine the one herdr puts us in
/// (`agent_id::session_here`, read by `var`). A `socket` other than the pane's own names none of
/// ours, so nothing is guessed for it.
fn host_session(
    given: Option<String>,
    kind: crate::fleet_config::MuxKind,
    socket: Option<&std::path::Path>,
    var: impl Fn(&str) -> Option<String>,
) -> Result<String> {
    if let Some(session) = given {
        return Ok(session);
    }
    if kind != crate::fleet_config::MuxKind::Herdr {
        bail!("pass --session <name>: the session this host runs its agents in");
    }
    let own = var("HERDR_SOCKET_PATH");
    socket
        .is_none_or(|s| own.is_some_and(|o| s == std::path::Path::new(&o)))
        .then(|| agent_id::session_here(var))
        .flatten()
        .context(
            "which herdr session? Run this in a herdr pane, or pass --session <name> \
             (`herdr session list` shows the names; the default one is `default`)",
        )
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

fn main() -> Result<()> {
    // First: a tick of a sealed host hides before anything else (#3239).
    // SAFETY: no thread has started yet, here and at the `set_var` below.
    unsafe { tick::handed::take() };
    // SAFETY: as above.
    unsafe { seat::take_thread() };
    let matches = Cli::command().get_matches();
    let mut cli = Cli::from_arg_matches(&matches).unwrap_or_else(|e| e.exit());
    cli.project_given =
        matches.value_source("project") == Some(clap::parser::ValueSource::CommandLine);
    // An agent in a chat has no pane to name its session: the chat's file does, for every
    // command that asks the environment.
    if let Ok(paths) = Paths::resolve(&cli.instance) {
        match mux::taken::chat_here(&paths.dir, seat::var) {
            mux::taken::Shell::Neither => {}
            mux::taken::Shell::Chat(here) => {
                // SAFETY: as above.
                unsafe { std::env::set_var("HERDR_SESSION", &here.session) };
                // The hooks are the coordinator's: a taken chat's project has none of the
                // fleet's.
                if let Some(place) = seat::coordinator_chat(&paths.dir, seat::var) {
                    seat::note_chat(place);
                }
            }
            // What says who this is goes, so that no command and no hook speaks as the pane's
            // agent; `--as` on the command line still says it.
            mux::taken::Shell::Marked => {
                for key in seat::PANE_MARKS.iter().chain(&["AGENT_FLEET_AGENT"]) {
                    // SAFETY: as above.
                    unsafe { std::env::remove_var(key) };
                }
                if matches.value_source("me") == Some(clap::parser::ValueSource::EnvVariable) {
                    cli.me = None;
                }
                seat::note_marked();
            }
        }
    }
    // A daemon's last lines reach its old output, however it ends.
    let _log = daemon_log::AtEnd;
    run(matches, cli).inspect_err(daemon_log::failed)
}

/// Which page this program embeds (#2006), in words the builds that ship look for in the file.
const PAGE: &str = concat!("agent-fleet-page:", env!("AGENT_FLEET_PAGE_FROM"));

#[tokio::main]
async fn run(matches: clap::ArgMatches, mut cli: Cli) -> Result<()> {
    if matches.value_source("instance") == Some(clap::parser::ValueSource::DefaultValue)
        && let Some(session) = agent_id::session_here(|k| std::env::var(k).ok())
        && let Ok(base) = Paths::base()
        && let config = tmpdir::config_base()
        && let Some(name) = client::session_instance(&base, config.as_deref(), &session, || {
            setup::named_session(config.as_deref()?)
        })
    {
        cli.instance = name;
    }
    if let Cmd::HandIn { repo, .. } = &cli.cmd
        && matches.value_source("instance") == Some(clap::parser::ValueSource::DefaultValue)
        && let Some(name) = cli::chat::instance_for(repo, cli.hub.is_some()).await?
    {
        cli.instance = name;
    }
    // Every command reads `[forge]` (#2141): nothing is dispatched before this line, and
    // tests/forge_gate.rs holds it so.
    if let Ok(paths) = Paths::resolve(&cli.instance) {
        forge::read_from(fleet_config::machine_dir(&cli.instance), paths.dir);
    }
    // Before anything that reads a config or asks a hub: every new pane on macOS runs it (#2481).
    if let Cmd::LowerCheck { pid } = cli.cmd {
        let said = crate::platform::lower_answer(crate::platform::base_priority(pid));
        println!("{said}");
        if said != "low" {
            // The pane's guard takes the output; this stays on its screen.
            eprintln!("agent-fleet: lower check of process {pid}: {said}");
        }
        return Ok(());
    }
    if let Cmd::Api { cmd } = &cli.cmd {
        match cmd {
            ApiCmd::Schema => println!("{}", serde_json::to_string_pretty(&api_schema())?),
            ApiCmd::Fold { db, since_ms } => println!("{}", replay::fold(db, *since_ms)?),
            ApiCmd::Replay { db, days, against } => replay::run_replay(db, *days, against)?,
        }
        return Ok(());
    }
    if let Cmd::Worktree {
        cmd: WorktreeCmd::Claim { path },
    } = &cli.cmd
    {
        let paths = Paths::from_env(&cli.instance)?;
        let hub = cli.hub.clone().or_else(|| paths.hub_url(&cli.instance));
        let (hub, token) = (hub.as_deref(), cli.token_file.as_deref());
        let path = path.to_string_lossy();
        let said = born::claim(&paths, hub, token, &host_name(&cli), &path).await?;
        println!("{said}");
        return Ok(());
    }
    if let Cmd::Hook { cmd } = &cli.cmd {
        // A hook must never break the program it wraps: every error is swallowed inside, and
        // the bash guard and the wrapped status line run even when the instance directory
        // cannot be made.
        let paths = Paths::from_env(&cli.instance).ok();
        if let Some(paths) = &paths {
            seat::hooked(&paths.dir, seat::var);
        }
        // `None` in a fleet with no hub yet: the hooks then send and spool nothing, and what
        // judges a command goes on.
        let hub = (cli.hub.clone()).or_else(|| paths.as_ref()?.hub_url(&cli.instance));
        let hub = hub.as_deref();
        match cmd {
            HookCmd::Bash { grok, agy } => {
                // How this program reads a refusal.
                let refuse = |why: &str| -> ! {
                    if *agy {
                        println!("{}", kill::agy_deny(why));
                        std::process::exit(0);
                    }
                    eprintln!("{why}");
                    std::process::exit(2);
                };
                kill::refuse_after(|k| std::env::var(k).ok());
                let mut input = String::new();
                let read = std::io::Read::read_to_string(&mut std::io::stdin(), &mut input);
                if *grok {
                    // Grok's guard: every way out but a recognised, allowed call is exit 2.
                    let grok_home = std::env::var_os("GROK_HOME").map(std::path::PathBuf::from);
                    let known = read
                        .map_err(|_| kill::GROK_UNKNOWN_CALL)
                        .and_then(|_| kill::from_grok(&input, grok_home.as_deref()));
                    match known {
                        Ok(known) => input = known,
                        Err(why) => refuse(why),
                    }
                } else if *agy {
                    let known = read
                        .map_err(|_| kill::AGY_UNKNOWN_CALL)
                        .and_then(|_| kill::from_agy(&input));
                    match known {
                        Ok(Some(known)) => input = known,
                        // Nothing printed: `allow`, and a JSON with no decision, would approve
                        // what agy itself would ask about.
                        Ok(None) => std::process::exit(0),
                        Err(why) => refuse(why),
                    }
                } else {
                    // Claude passes any exit but 2 (#2894).
                    if read.is_err() && kill::wide_marked(&|k| std::env::var(k).ok()) {
                        refuse("agent-fleet: the fleet's guard cannot read this tool call");
                    }
                    read?;
                }
                if let Some(msg) = kill::hook(&input) {
                    refuse(&msg);
                }
                // What a claude the fleet widened to no questions is refused beside that.
                let env = |k: &str| std::env::var(k).ok();
                if let Some(msg) = kill::wide_refusal(&input, &env, &git::untrusted, *agy) {
                    refuse(&msg);
                }
                let queue = paths
                    .as_ref()
                    .map(|p| crate::heavy::data_root(&p.dir, &cli.instance));
                if let Some(msg) = kill::heavy_guard(&input, queue.as_deref()) {
                    refuse(&msg);
                }
                // A pane in the repository's own checkout — a lead's, by default — shares it
                // with the deployed binary and every in-place agent: nothing in it moves HEAD.
                // The pane lookup runs only when a move was found, so plain calls pay nothing.
                if let Some(msg) = kill::checkout_guard(&input).await {
                    refuse(&msg);
                }
                if let Some((w, agent, pane)) = kill::herdr_hook(&input).await {
                    let why = kill::pane_refusal(&w, &agent, &pane);
                    if let Some(paths) = &paths {
                        let record = kill::pane_refused(host_name(&cli), pane, agent, &w);
                        let body = Known::PaneRefused(record);
                        signal::log(
                            paths,
                            hub,
                            cli.token_file.as_deref(),
                            &cli.project,
                            &host_name(&cli),
                            body,
                        )
                        .await;
                    }
                    refuse(&why);
                }
            }
            HookCmd::Statusline { line, cmd } => {
                quota::statusline(
                    cmd,
                    *line,
                    paths.as_ref(),
                    hub,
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
                    let (token, host) = (cli.token_file.as_deref(), host_name(&cli));
                    let var = |k: &str| std::env::var(k).ok();
                    // A `Stop` with a question and no card is refused: the turn goes on, so no
                    // `turn_end` is written for it.
                    let machine = fleet_config::machine_dir(&cli.instance);
                    let card = signal::card_hook(
                        paths,
                        hub,
                        token,
                        &host,
                        machine.as_deref(),
                        &input,
                        var,
                    );
                    if let Some(out) = card.await {
                        let _ = std::io::Write::write_all(
                            &mut std::io::stdout().lock(),
                            format!("{out}\n").as_bytes(),
                        );
                    } else {
                        if let Some(out) =
                            signal::card_reminder(paths, hub, token, &host, &input, var).await
                        {
                            let _ = std::io::Write::write_all(
                                &mut std::io::stdout().lock(),
                                format!("{out}\n").as_bytes(),
                            );
                        }
                        signal::hook(paths, hub, token, &cli.project, &host, &input).await;
                    }
                }
                std::process::exit(0);
            }
            HookCmd::Unread { .. } => {
                let mut input = String::new();
                let _ = std::io::Read::read_to_string(&mut std::io::stdin(), &mut input);
                if let Some(paths) = &paths {
                    let token = cli.token_file.as_deref();
                    born::hook(paths, hub, token, &host_name(&cli), &input).await;
                }
                if let Some(paths) = &paths
                    && let Some(out) = signal::unread_hook(
                        paths,
                        hub,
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
            HookCmd::Answered { .. } => {
                let mut input = String::new();
                let _ = std::io::Read::read_to_string(&mut std::io::stdin(), &mut input);
                if let Some(out) = chat_folder::answered(&input) {
                    let _ = std::io::Write::write_all(
                        &mut std::io::stdout().lock(),
                        format!("{out}\n").as_bytes(),
                    );
                }
                std::process::exit(0);
            }
            HookCmd::Look { .. } => {
                let mut input = String::new();
                let _ = std::io::Read::read_to_string(&mut std::io::stdin(), &mut input);
                // In the seated chat alone, as `main` found at its start: not in a shell of
                // that chat that carries a pane's mark.
                if seat::noted_chat().is_some()
                    && let Ok(own) = cmdline::this_exe()
                    && let Some(out) =
                        chat_folder::look(&input, &own, std::env::var_os("PATH").as_deref())
                {
                    let _ = std::io::Write::write_all(
                        &mut std::io::stdout().lock(),
                        format!("{out}\n").as_bytes(),
                    );
                }
                std::process::exit(0);
            }
            HookCmd::Brief { args } => {
                let file = args.first().map(std::path::Path::new);
                if let Some(said) = file.and_then(lean::reminder::words) {
                    let _ = std::io::Write::write_all(
                        &mut std::io::stdout().lock(),
                        format!("{said}\n").as_bytes(),
                    );
                }
                std::process::exit(0);
            }
            HookCmd::Mail { .. } => {
                let mut input = String::new();
                let _ = std::io::Read::read_to_string(&mut std::io::stdin(), &mut input);
                if let Some(paths) = &paths {
                    let token = cli.token_file.as_deref();
                    born::hook(paths, hub, token, &host_name(&cli), &input).await;
                }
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
    if let Cmd::Release { commit, notes, .. } = &cli.cmd {
        let here = std::env::current_dir()?;
        match release::plan(&here, &forge::program(), commit.as_deref()).await? {
            Ok(r) => {
                if let Some(path) = notes {
                    std::fs::write(path, &r.notes)?;
                }
                println!("commit={}\nversion={}", r.commit, r.version);
            }
            // Who named a commit asked for that one: not getting it is a failure.
            Err(why) if commit.is_some() => anyhow::bail!("no release: {why}"),
            Err(why) => {
                eprintln!("no release: {why}");
                println!("commit=");
            }
        }
        return Ok(());
    }
    // Before the context: a look makes no data dir.
    if let Cmd::Rules { .. } = &cli.cmd {
        let paths = Paths::resolve(&cli.instance)?;
        return cli::rules::run(&Ctx { cli, paths }).await;
    }
    if let Cmd::Handoff { dry_run: true, .. } = &cli.cmd {
        let paths = Paths::resolve(&cli.instance)?;
        return cli::spawns::handoff(&Ctx { cli, paths }).await;
    }
    if let Cmd::Init | Cmd::Coordinator { cmd: None, .. } = &cli.cmd {
        return machine_config(&cli).await;
    }
    if let Cmd::Repo {
        cmd: RepoCmd::Add { .. } | RepoCmd::Ls | RepoCmd::Rules { .. },
    } = &cli.cmd
    {
        return machine_config(&cli).await;
    }
    if let Cmd::Repo {
        cmd: RepoCmd::Sample { print, write, .. },
    } = &cli.cmd
        && (print.is_some() || *write)
    {
        return machine_config(&cli).await;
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
        return cli::ctx::screen(&fleets, on.unwrap_or(0)).await;
    }
    // Before the context, as `setup --check`: it only looks.
    if let Cmd::Repo {
        cmd: RepoCmd::Check { repo },
    } = &cli.cmd
    {
        let repo = repo.clone();
        let paths = Paths::resolve(&cli.instance)?;
        return cli::coordinator::repo_check(&Ctx { cli, paths }, repo).await;
    }
    // Before the paths: it needs no settings, data dir or hub.
    if let Cmd::Setup { guide: true, .. } = &cli.cmd {
        cli::onboard::guide();
        return Ok(());
    }
    if let Cmd::Setup {
        chat_skill: true,
        remove,
        ..
    } = &cli.cmd
    {
        return cli::onboard::chat_skill(&cli.instance, *remove);
    }
    if let Cmd::PrepareDowngrade { apply } = cli.cmd {
        let paths = Paths::resolve(&cli.instance)?;
        let ctx = Ctx { cli, paths };
        return cli::onboard::prepare_downgrade(&ctx, apply).await;
    }
    // Before the context: no data dir is made before `setup` changes something.
    if let Cmd::Setup {
        guide: _,
        chat_skill: _,
        check,
        remove,
        repo,
        checkout,
        no_forge,
        forge,
        url,
        required_jobs,
        program,
        session,
        port,
        agreed,
        merges,
        service,
        no_service,
        test,
        again,
    } = &cli.cmd
    {
        let answers = cli::onboard::Answers {
            repo: repo.clone(),
            checkout: checkout.clone(),
            no_forge: *no_forge,
            forge: forge.clone(),
            url: url.clone(),
            required_jobs: required_jobs.clone(),
            program: program.clone(),
            session: session.clone(),
            port: *port,
            agreed: agreed.clone(),
            merges: merges.clone(),
            service: *service,
            no_service: *no_service,
            test: *test,
            again: *again,
        };
        let (check, remove) = (*check, *remove);
        let paths = Paths::resolve(&cli.instance)?;
        let ctx = Ctx { cli, paths };
        if check {
            return cli::onboard::check(&ctx).await;
        }
        return cli::onboard::setup_fleet(ctx, remove, answers).await;
    }
    let mut ctx = Ctx {
        paths: Paths::from_env(&cli.instance)?,
        cli,
    };
    // `repo sample` with nothing to print or write is a spawn with the brief in the binary.
    if let Cmd::Repo {
        cmd: RepoCmd::Sample {
            repo, profile, yes, ..
        },
    } = &ctx.cli.cmd
    {
        match cli::spawns::sample_agent(&ctx, repo.clone(), profile.clone(), *yes).await? {
            Some(spawn) => ctx.cli.cmd = spawn,
            None => return Ok(()),
        }
    }
    let now = Utc::now();
    match &ctx.cli.cmd {
        Cmd::Api { .. }
        | Cmd::Init
        | Cmd::PrepareDowngrade { .. }
        | Cmd::Rules { .. }
        | Cmd::Release { .. }
        | Cmd::Setup { .. }
        | Cmd::Coordinator { cmd: None, .. }
        | Cmd::Repo {
            cmd:
                RepoCmd::Add { .. }
                | RepoCmd::Ls
                | RepoCmd::Rules { .. }
                | RepoCmd::Check { .. }
                | RepoCmd::Sample { .. },
        } => unreachable!("handled above"),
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
        Cmd::Coordinator {
            cmd: Some(CoordinatorCmd::Move { to }),
            ..
        } => {
            return match to.as_str() {
                "t3code" => cli::coordinator_move::into_chat(&ctx).await,
                _ => cli::coordinator_move::back(&ctx).await,
            };
        }
        Cmd::Coordinator {
            cmd: Some(CoordinatorCmd::Forget),
            ..
        } => return cli::coordinator::forget(&ctx.paths.dir),
        Cmd::Coordinator {
            cmd: Some(CoordinatorCmd::Claim { word }),
            ..
        } => return cli::coordinator_move::claim(&ctx, word).await,
        Cmd::Hub { listen, db, check } => {
            checkpoint::note_build();
            if *check {
                let db = db.clone().unwrap_or_else(|| ctx.paths.hub_db());
                println!("ok: {} events", hub::check(&db, &ctx.paths.hub_tokens())?);
                return Ok(());
            }
            // Started by a limited agent's command, the hub would end with it (#2216).
            limits::leave("hub", &ctx.paths.dir);
            log_to_file("hub", &ctx);
            let token_file = ctx
                .cli
                .token_file
                .clone()
                .unwrap_or_else(|| ctx.paths.token());
            let token = client::read_or_create_token(&token_file)?;
            let tokens = hub::Tokens::load(token, &ctx.paths.hub_tokens())?;
            let hub_file = hub::hub_file_for(db.as_deref(), &ctx.paths);
            if hub_file.is_none() {
                eprintln!(
                    "agent-fleet hub: --db is not this instance's db; not writing its hub file (clients: set AGENT_FLEET_HUB)"
                );
            }
            let db = db.clone().unwrap_or_else(|| ctx.paths.hub_db());
            // A broken fleet.toml never keeps the hub down: the switch is off then.
            let switches = match crate::fleet_config::machine_dir(&ctx.cli.instance)
                .map(|d| crate::fleet_config::hub_config(&d))
                .transpose()
            {
                Ok(c) => c.unwrap_or_default(),
                Err(e) => {
                    eprintln!("agent-fleet hub: [hub]: {e:#}; going by its defaults");
                    Default::default()
                }
            };
            let phones = match crate::fleet_config::machine_dir(&ctx.cli.instance)
                .map(|d| crate::fleet_config::phones_config(&d))
                .transpose()
            {
                Ok(c) => c.flatten(),
                Err(e) => {
                    eprintln!("agent-fleet hub: [phones]: {e:#}; not listening for phones");
                    None
                }
            };
            // Not in `serve`: tests call it in-process, and this sets the process PATH (#634).
            host::init_path().await;
            let host = ctx.host_name();
            pane_keeper::end_with_a_last_word();
            hub::serve(
                listen,
                &db,
                hub_file.as_deref(),
                tokens,
                switches,
                host,
                ctx.cli.instance.clone(),
                phones,
            )
            .await?;
        }
        Cmd::Panes { cmd } => return cli::panes::run(&ctx, cmd),
        Cmd::Peer { .. } => return cli::peers::peer(&ctx).await,
        Cmd::MintToken { scope, out } => {
            if scope.starts_with("peer:") {
                cli::peers::operator_only(&ctx).await?;
            }
            hub::mint(&ctx.paths.hub_tokens(), scope, out)?;
            // The hub reads pane tokens at each connection, the others when it starts.
            let next = match scope.strip_prefix("panes:") {
                Some(host) => {
                    format!("copy it to {host} and run `agent-fleet panes on <the copy>` there")
                }
                None if scope.starts_with("peer:") => "copy it to the other hub's machine and run \
                     `agent-fleet peer add <name> <url of this hub> --token-file <the copy>` there"
                    .into(),
                None => "restart the hub to accept it".into(),
            };
            eprintln!("wrote a {scope} token to {}; {next}", out.display());
        }
        Cmd::HostInstall { user, host_args } => {
            let (Some(file), Some(hub)) = (&ctx.cli.token_file, &ctx.cli.hub) else {
                bail!(
                    "host-install needs --token-file (the host's minted host:<name> token) and \
                     --hub (the hub's address)"
                );
            };
            hostseal::install(user, file, hub, host_args)?;
        }
        Cmd::JobRun { dir } => job::main(dir).await?,
        Cmd::HostLaunch {
            user,
            sealed,
            exe,
            args,
        } => {
            hostseal::launch(user.as_deref(), sealed, exe, args)?;
        }
        Cmd::Host {
            herdr_socket,
            session,
            repos,
            locks,
            stall_min,
            waiting_min,
            stuck_act,
            check,
        } => {
            checkpoint::note_build();
            if *check {
                // Whoever started it may be gone: it never runs on for good.
                std::thread::spawn(|| {
                    std::thread::sleep(update::FOLD_AHEAD_MAX + std::time::Duration::from_secs(60));
                    std::process::exit(1)
                });
                // Read before the log: a refusal that comes later is new to the host's start.
                let refused = client::verdicts_of(&ctx.paths.spool())?;
                let refused = refused.into_iter().map(|v| v.id).collect();
                let events = checkpoint::host::ahead(&ctx.paths.replica(), refused)?;
                println!("the state of {events} events is saved");
                return Ok(());
            }
            host_start::clock();
            // Before the host hides itself: after that it cannot set its own score (#2216).
            limits::leave("host", &ctx.paths.dir);
            hostseal::adopt();
            pane_keeper::end_with_a_last_word();
            log_to_file("host", &ctx);
            // Before it writes anything: a fleet with no hub's address has none to serve (#3016).
            let hub = ctx.hubs()?;
            let config_dir = crate::fleet_config::machine_dir(&ctx.cli.instance);
            let kind = match &config_dir {
                Some(d) => crate::fleet_config::mux_kind(d)?,
                None => crate::fleet_config::MuxKind::Herdr,
            };
            let session = host_session(session.clone(), kind, herdr_socket.as_deref(), |k| {
                std::env::var(k).ok()
            })?;
            // A `[heavy]` section makes the machine's heavy queue a lock the host reports on:
            // the board shows its holder and its waiters with no extra wiring. It is read
            // from the root config dir — the one machine-wide place every instance shares,
            // as `run --heavy` reads it.
            let mut lock_dirs = locks.clone();
            let mut heavy_root = None;
            if let Some(d) = crate::fleet_config::machine_dir(crate::client::DEFAULT_INSTANCE)
                && crate::fleet_config::heavy_config(&d)?.is_some()
            {
                let root = crate::heavy::data_root(&ctx.paths.dir, &ctx.cli.instance);
                let dir = crate::heavy::dir(&root);
                heavy_root = Some(root);
                if !lock_dirs
                    .iter()
                    .any(|(n, l)| n == crate::heavy::HEAVY || l == &dir)
                {
                    lock_dirs.push((crate::heavy::HEAVY.to_string(), dir));
                }
            }
            let scratch = scratch_host::disposable(&ctx.paths.dir);
            let mut repos = repos.clone();
            if let Some(root) = &scratch {
                let socket_flag = matches
                    .subcommand_matches("host")
                    .and_then(|m| m.value_source("herdr_socket"))
                    == Some(clap::parser::ValueSource::CommandLine);
                let tmux = std::env::var_os("TMUX_TMPDIR").map(PathBuf::from);
                if let Some(why) = scratch_host::refuse_mux(
                    kind,
                    socket_flag,
                    tmux.as_deref(),
                    config_dir.as_deref(),
                    &ctx.cli.instance,
                ) {
                    bail!(
                        "a scratch host (its data dir {} is inside {}) does not start: {why}",
                        ctx.paths.dir.display(),
                        root.display()
                    );
                }
                eprintln!("{}", scratch_host::notice(&ctx.paths.dir, root));
                repos.retain(|(_, d)| scratch_host::disposable(d).is_some());
                // Agents' scratch folders too: not beside a live agent's of the same name.
                tmpdir::keep_inside(&ctx.paths.dir);
            }
            // A copy of a shipped text that nobody edited follows the program (#2823).
            if let Some(dir) = config_dir.as_deref() {
                for line in shipped::renew(dir) {
                    eprintln!("agent-fleet host: {line}");
                }
            }
            let mut port = mux::for_host(
                kind,
                herdr_socket.clone(),
                &ctx.cli.instance,
                &session,
                match (&config_dir, kind) {
                    (Some(d), crate::fleet_config::MuxKind::T3Code) => {
                        mux::t3_settings(d, &ctx.paths.dir)?
                    }
                    _ => None,
                },
            )?;
            if scratch.is_some() {
                port = port.without_units();
            }
            let cfg = host::Config {
                host: ctx.host_name(),
                session: session.clone(),
                mux: port.with_seat(&ctx.paths.dir, &session, &ctx.cli.instance),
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
                            .or_else(|| crate::fleet_config::slug_of(d))
                            .map(|s| (s, d.clone()))
                    })
                    .collect(),
                config_dir,
                locks: lock_dirs,
                heavy_root,
                lower: crate::fleet_config::lowers(),
                stall_min: *stall_min,
                waiting_min: *waiting_min,
                stuck_act: *stuck_act,
                scratch,
            };
            // Before anything of this host is on the disk (#2968).
            let settled = since::host_starts(&cfg.data_dir)?;
            // Held while this host runs; the exec of a self-update lets it go and takes it anew.
            let every = std::time::Duration::from_secs(5);
            let (dir, flags) = (&cfg.data_dir, &cfg.checkouts);
            crate::fleet_config::hold_flags(dir, flags, &cfg.host, &hub, every).await;
            // The chat's folder, for a seated coordinator (#2227). Written again at each
            // start when the program's path or the hooks changed.
            if let Err(e) = cmdline::this_exe().and_then(|exe| {
                let fleet = chat_folder::Fleet {
                    instance: &ctx.cli.instance,
                    host: &cfg.host,
                    hub: ctx.cli.hub.as_deref(),
                    token_file: ctx.cli.token_file.as_deref(),
                };
                chat_folder::remember(&fleet);
                cmdline::note_running_build(&cfg.data_dir);
                chat_folder::write_if_seated(&cfg.data_dir, &exe, &fleet)
            }) {
                eprintln!("agent-fleet host: the coordinator's chat folder: {e:#}");
            }
            // Without `--as`: the tick writes as the host.
            let mut tick = ctx.cli.passed_on();
            tick.extend(["coordinator".into(), "tick".into()]);
            let instance = ctx.cli.instance.clone();
            let (client, hub_db) = (ctx.client()?, ctx.paths.hub_db());
            let (dir, given) = (ctx.paths.dir.clone(), ctx.cli.hub.clone());
            let named = instance.clone();
            tokio::spawn(async move {
                hub_file::keep(&Paths { dir }, &named, given.as_deref(), tokio::time::sleep).await;
            });
            host_loops::run(cfg, settled, client, hub_db, tick, instance).await?;
        }
        Cmd::Tui { all: false } => {
            // The screen would hide the line that says why.
            ctx.hubs()?;
            cli::ctx::screen(std::slice::from_ref(&ctx), 0).await?
        }
        Cmd::Tui { all: true } => unreachable!("runs before the context"),
        Cmd::Dev { cmd } => {
            let read = match worktree::ownership(&ctx).await {
                Ok((own, note)) => {
                    if let Some(note) = note {
                        eprintln!("agent-fleet: {note}");
                    }
                    Some(own)
                }
                Err(e) if matches!(cmd, dev::Cmd::Clean { .. }) => bail!(
                    "cannot read the fleet state, nothing cleaned \
                     (is it another --instance?): {e:#}"
                ),
                Err(e) => {
                    eprintln!("agent-fleet: fleet state unreadable, agents unknown: {e:#}");
                    None
                }
            };
            let s = read.as_ref().map(|o| o.state.clone()).unwrap_or_default();
            let registered = match crate::fleet_config::machine_dir(&ctx.cli.instance) {
                Some(d) => crate::fleet_config::registered(&d)?,
                None => Default::default(),
            };
            let cwd = std::env::current_dir()?;
            let here: Option<PathBuf> = scan::repo_of(&cwd.to_string_lossy()).await.map(Into::into);
            let host = ctx.host_name();
            let colour = std::io::stdout().is_terminal();
            match cmd {
                dev::Cmd::Ls { repo } | dev::Cmd::Clean { repo, .. } => {
                    let clean = matches!(cmd, dev::Cmd::Clean { .. });
                    let mut repos =
                        worktree::repos(registered, &s, &host, here.clone(), repo.as_deref())?;
                    if clean {
                        let list = Ok(connected::list(&ctx.cli.instance)?);
                        let ground = connected::Ground::new(list, Default::default());
                        // A person may clean the one they are in; an agent only stands in it.
                        let here = here.filter(|_| cli::teardown::person().is_ok());
                        repos.retain(|(slug, dir)| {
                            let may = ground.serves(dir) || here.as_ref() == Some(dir);
                            if !may {
                                eprintln!("agent-fleet: {slug} is not connected: left as it is");
                            }
                            may
                        });
                    }
                    let mut out = worktree::run(&ctx, &repos, read.as_ref(), clean).await;
                    if !clean {
                        // In the repository's own line, as `repo ls` says it (#1891).
                        let machine = crate::fleet_config::machine_dir(&ctx.cli.instance);
                        for (slug, dir) in &repos {
                            let found = repo_scripts::check_all(dir, machine.as_deref()).await;
                            if repo_scripts::word(&found) == repo_scripts::NO_CLEANUP {
                                let line = format!("{slug} {}", dir.display());
                                let said = format!("{line}  {}\n", repo_scripts::NO_CLEANUP);
                                out = out.replacen(&format!("{line}\n"), &said, 1);
                            }
                        }
                    }
                    print!("{out}");
                }
                dev::Cmd::Agents => {
                    let Some(repo) = here else {
                        bail!("not in a git checkout");
                    };
                    // A repository GitHub does not name is known by its `[repos]` entry; with
                    // neither there is no pull request to show beside an agent.
                    let name = crate::fleet_config::slug_of(&repo)
                        .or_else(|| worktree::name_of(&registered, &repo));
                    let prs = match name {
                        Some(slug) => prs::open_prs(&slug, false).await.unwrap_or_else(|e| {
                            eprintln!("agent-fleet: PRs unknown: {e:#}");
                            Vec::new()
                        }),
                        None => Vec::new(),
                    };
                    let repo = repo.to_string_lossy();
                    print!(
                        "{}",
                        prs::agents(&s, &host, &repo, &prs, &dev::slots()?, colour)
                    );
                }
                dev::Cmd::Prs => {
                    let found = worktree::repos(registered, &s, &host, here, None)?;
                    let mut repos = Vec::new();
                    for (slug, dir) in found {
                        let prs = prs::open_prs(&slug, true).await;
                        repos.push((slug, dir, prs));
                    }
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
            let checkouts = crate::fleet_config::machine_dir(&ctx.cli.instance)
                .and_then(|d| crate::fleet_config::registered(&d).ok())
                .unwrap_or_default();
            let mut s = ctx.state_to_show().await?;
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
            // The log keeps a detached job's command cut (#2663): on its own machine the live
            // process says the whole line and where it runs, for this display alone.
            {
                let procs = scan::Procs::read();
                for d in s.detached.values_mut().filter(|d| d.host == host) {
                    let live = (procs.0.get(&d.pid)).filter(|p| p.started == Some(d.started));
                    if let Some(p) = live {
                        let line = p.args.as_deref().unwrap_or(&p.name);
                        let folder = scan::cwd_of(d.pid).map(|c| format!(" in {c}"));
                        d.cmd = Some(format!("{line}{}", folder.unwrap_or_default()));
                    }
                }
            }
            print!("{}", ui::ps_in(&s, now, &checkouts, &roots));
            print!("{}", ui::waiting_tasks(&s, now))
        }
        Cmd::Room => {
            let client = ctx.client()?;
            let state = client.state().await?;
            let since = now - chrono::Duration::hours(24);
            let events = client
                .events_of(&["agent.usage"], room::cursor(&state, since))
                .await?;
            let peaks = scorecard::peaks(&events, now, since);
            print!("{}", room::render(&room::room(&state, &peaks, now), &state));
        }
        Cmd::Top => print!(
            "{}",
            top::run(&ctx.state_to_show().await?, &ctx.host_name())
        ),
        Cmd::Peek { agent } => return cli::peek::run(&ctx, agent).await,
        Cmd::Found { json, change } => {
            if let Some(task) = &change.propose {
                let session = change.session.as_deref();
                return cli::found::take::propose(&ctx, task, &change.chat, session).await;
            }
            return match (&change.take, &change.release) {
                (Some(_), _) => cli::found::take::take(&ctx, change).await,
                (_, Some(name)) => cli::found::take::release(&ctx, name).await,
                _ => cli::found::run(&ctx, *json).await,
            };
        }
        Cmd::Pair => return cli::phones::pair(&ctx).await,
        Cmd::Devices { cmd } => return cli::phones::devices(&ctx, cmd.as_ref()).await,
        Cmd::SelfUpdate { host: only } => {
            let s = ctx.client()?.state().await?;
            // Up = a `host.health` in the last 3 minutes; they report every minute.
            let mut hosts: Vec<String> = s
                .hosts
                .iter()
                .filter(|(_, h)| now - h.ts < chrono::Duration::minutes(3))
                .map(|(name, _)| name.clone())
                .filter(|name| only.as_ref().is_none_or(|only| only == name))
                .collect();
            if hosts.is_empty() {
                match only {
                    Some(only) => bail!("{only} has not reported in the last 3 minutes"),
                    None => bail!("no host has reported in the last 3 minutes"),
                }
            }
            let up = hosts.len();
            hosts.retain(|h| match update::merge_under_way(&s, h, now) {
                Some(why) => {
                    eprintln!(
                        "skipping {h}: {why}; run `agent-fleet self-update --host {h}` once it ends"
                    );
                    false
                }
                None => true,
            });
            if hosts.is_empty() {
                bail!("every host is skipped; nothing was asked");
            }
            // One request for every host, unless only some are asked: then one each.
            let asks: Vec<(Option<String>, Vec<String>)> = if only.is_none() && hosts.len() == up {
                vec![(None, hosts)]
            } else {
                hosts
                    .into_iter()
                    .map(|h| (Some(h.clone()), vec![h]))
                    .collect()
            };
            // `update.requested` lists `host` as its writer; that is a schema rule, not access
            // control (one shared token, actors name themselves). The request makes every host
            // it asks rebuild and restart.
            let by = Actor {
                kind: ActorKind::Host,
                id: format!("host:{}", ctx.host_name()),
            };
            let mut written = Vec::new();
            for (host, hosts) in asks {
                let body = Known::UpdateRequested(UpdateRequested { host, target: None });
                let envelope = Envelope::new(by.clone(), &ctx.cli.project, body);
                written.push((ctx.write(envelope).await?, hosts));
            }
            let client = ctx.client()?;
            let waited = futures_util::future::join_all(
                written
                    .iter()
                    .map(|(id, hosts)| update::wait(&client, id, hosts)),
            )
            .await
            .into_iter()
            .collect::<Result<Vec<()>>>();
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
        Cmd::Leads { repo, work } => {
            return cli::leads::run(&ctx, repo.as_deref(), work.as_deref()).await;
        }
        Cmd::Assess(args) => return cli::assess::run(&ctx, args).await,
        Cmd::Digest => {
            let state = ctx.client()?.state().await?;
            let digest = crate::slow::digest(&state, chrono::Utc::now(), &|_| {
                crate::fleet_config::SlowConfig::default()
            });
            let dir = crate::fleet_config::machine_dir(&ctx.cli.instance);
            let leads = crate::slow::lead_lines(&state, dir.as_deref());
            println!("{}", crate::slow::with_leads(digest, &leads));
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
            flow,
            disk,
            did,
            tokens,
            parts,
            per_pr,
            json,
            ..
        } => {
            let client = ctx.client()?;
            if *per_pr {
                let state = client.state().await?;
                let events = client.all_events().await?;
                let days = since.map_or(7, |s| s.unsigned_abs().div_ceil(86_400));
                let today = chrono::Utc::now().date_naive();
                let v = per_pr::per_pr(&events, &state, today, days);
                if *json {
                    println!("{}", serde_json::to_string_pretty(&v)?);
                } else {
                    print!("{}", per_pr::render(&v));
                }
            } else if *tokens {
                let state = client.state().await?;
                let days = since.map_or(14, |s| s.unsigned_abs().div_ceil(86_400));
                let own = match fleet_config::machine_dir(&ctx.cli.instance) {
                    Some(dir) => fleet_config::prices_override(&dir)?,
                    None => None,
                };
                let prices = prices::Table::load(own)?;
                let today = chrono::Utc::now().date_naive();
                let v = tokens::report::report(&state, today, days, Some(&prices));
                if *json {
                    println!("{}", serde_json::to_string_pretty(&v)?);
                } else {
                    print!("{}", tokens::report::render(&v, *parts));
                }
            } else if *did {
                let v = client.did().await?;
                if *json {
                    println!("{}", serde_json::to_string_pretty(&v)?);
                } else {
                    print!("{}", did::render(&v));
                }
            } else if *disk {
                let v = client.disk().await?;
                if *json {
                    println!("{}", serde_json::to_string_pretty(&v)?);
                } else {
                    print!("{}", freed::render(&v));
                }
            } else if *flow {
                let v = client.flow().await?;
                if *json {
                    println!("{}", serde_json::to_string_pretty(&v)?);
                } else {
                    print!("{}", flow::render(&serde_json::from_value(v)?));
                }
            } else if *log {
                let v = client.stats(since.unwrap_or(24 * 3600)).await?;
                if *json {
                    println!("{}", serde_json::to_string_pretty(&v)?);
                } else {
                    print!("{}", ui::stats(&v)?);
                }
            } else {
                let window = chrono::Duration::seconds(since.unwrap_or(14 * 86400));
                let events = client.all_events().await?;
                let card = scorecard::compute(&events, now, window, *by);
                let res = (*by == scorecard::By::Agent)
                    .then(|| scorecard::resources(&events, now, window));
                if *json {
                    let mut v = serde_json::to_value(&card)?;
                    if let Some(r) = &res {
                        v["resources"] = serde_json::to_value(r)?;
                    }
                    println!("{}", serde_json::to_string_pretty(&v)?);
                } else {
                    print!("{}", scorecard::render(&card));
                    if let Some(r) = &res {
                        print!("{}", scorecard::render_resources(r));
                    }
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
        Cmd::ClaimTree { host, tree } => {
            let me = ctx.me().await?;
            if me.kind != event::ActorKind::Agent {
                bail!("only an agent claims a tree, for itself");
            }
            if !tree.starts_with('/') {
                bail!("{tree}: the tree must be an absolute path on {host}");
            }
            let body = Known::TreeClaim(event::TreeClaim {
                agent: me.id.clone(),
                host: host.clone(),
                tree: tree.clone(),
            });
            ctx.write(Envelope::new(me, &ctx.cli.project, body)).await?;
            println!("claimed {host}:{tree}");
        }
        Cmd::Rename { agent, new_name } => {
            if let Some(why) = crate::state::name_problem(new_name) {
                bail!(why);
            }
            // Decided against the hub's present and refused there, never spooled.
            let client = ctx.client()?;
            let state = client.state().await?;
            let from = if agent.starts_with("agent:") {
                state.current(agent).to_string()
            } else {
                up_named(&state, agent)?
            };
            let Some(pane) = state.agents.get(&from).and_then(|a| a.pane.clone()) else {
                bail!("{from} is not up in a pane (see `agent-fleet ps`)");
            };
            let base = from.rsplit_once('/').map_or("", |(b, _)| b);
            let to = format!("{base}/{new_name}");
            // A name an earlier session of the same job left is taken over, records and all.
            let prev = state.takes_name_over(&from, &to);
            let rule = match prev {
                Some(_) => state::SUCCEED,
                None => state::RENAME,
            };
            let body = Known::AgentRenamed(event::AgentRenamed {
                agent: to.clone(),
                pane: pane.clone(),
                from: Some(from.clone()),
                rule: rule.into(),
                prev,
            });
            // Read before the write: after it the host may have moved the label already.
            let label = workspace_note(&ctx.host_name(), &from, new_name, &pane).await;
            client
                .write_unspooled(&Envelope::new(ctx.me().await?, &ctx.cli.project, body))
                .await?;
            println!(
                "renamed {from} to {to}; its host renames herdr pane {pane} within a tick. The old name still reaches it. Its worktree and branch keep their names."
            );
            if let Some(label) = label {
                println!("{label}");
            }
        }
        Cmd::Adopt { pane, name } => {
            let (Some(sock), Some(session)) = (
                std::env::var_os("HERDR_SOCKET_PATH").map(mux::Mux::herdr),
                agent_id::session_here(|k| std::env::var(k).ok()),
            ) else {
                bail!("run adopt in a herdr pane: HERDR_SOCKET_PATH is unset");
            };
            if let Some(why) = sock.agent_name_problem(name) {
                bail!(why);
            }
            let state = ctx.state().await?;
            let host_name = ctx.host_name();
            let plan = adopt::plan(&state, &host_name, &session, pane, name)
                .map_err(anyhow::Error::msg)?;
            let got = mux::herdr_call(&sock, "agent.get", json!({ "target": pane })).await?;
            if mux::running_agent(&got).is_none() {
                bail!("pane {pane} holds no agent herdr knows");
            }
            mux::herdr_call(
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
                prev: None,
            });
            ctx.write(Envelope::new(ctx.me().await?, &ctx.cli.project, body))
                .await?;
            println!(
                "adopted {pane} as {}; its host registers it within a tick if the hub got the event (check: agent-fleet ps; if the hub was down more than 10 min, run adopt again)",
                plan.agent
            );
        }
        Cmd::Doctor { comeback: true, .. } => {
            let state = ctx.state_to_show().await?;
            let config = fleet_config::machine_dir(&ctx.cli.instance);
            let report = host::would_come_back_now(
                &ctx.paths.dir,
                config.as_deref(),
                &ctx.host_name(),
                &state,
            );
            println!("{report}");
        }
        Cmd::Doctor {
            left_out: Some(name),
            why,
            ..
        } => {
            if cli::remote_board::fleet_agent_here(&ctx).await? {
                bail!(
                    "--left-out silences what `doctor` says of this machine: only a person or the coordinator, ask them"
                );
            }
            let dir = fleet_config::machine_dir(&ctx.cli.instance)
                .context("this instance has no config folder")?;
            let by = ctx
                .me()
                .await
                .map_or_else(|_| "a person".to_string(), |a| a.id);
            let why = why.as_deref().unwrap_or_default();
            let at = now.format("%F %R UTC").to_string();
            let marked = shipped::leave_out(&dir, name, why, &by, &at)?;
            if marked.is_empty() {
                println!("{name}: nothing new to leave out");
            }
            for passage in marked {
                println!("left out of {name}: {passage}");
            }
        }
        Cmd::Doctor { json, apply, .. } => {
            // A program that was built with the page git holds may lack what its sources have.
            if !*json && std::hint::black_box(PAGE).ends_with("spare") {
                println!(
                    "this program has the board page kept in git, not one built from web/: \
                     `bun run build` in web/, then build again"
                );
            }
            let mut time = doctor::Budget::new(doctor::BUDGET);
            // Asked before the hub: it says what this machine lacks with no hub up (#1882).
            let path = std::env::var_os("PATH").unwrap_or_default();
            let mux = match crate::fleet_config::machine_dir(&ctx.cli.instance) {
                Some(d) => crate::fleet_config::mux_kind(&d).ok(),
                None => Some(Default::default()),
            };
            let mut missing = setup::missing(&path, mux);
            if !forge::any_connected_on_github() {
                missing.retain(|(program, _)| *program != "gh");
            }
            let mut missing = doctor::missing_findings(missing);
            let config = fleet_config::machine_dir(&ctx.cli.instance);
            if !*json && let Some(line) = limits::off_line(config.as_deref()) {
                println!("{line}");
            }
            let (line, since) = cli::onboard::since_here(&ctx, now);
            if !*json {
                println!("{line}");
            }
            missing.extend(since);
            // Before the hub as well: with an old file the hub is not found.
            if let Some((file, host)) = hub_file::old(&ctx.paths).await {
                let at = format!("{}:{}", ctx.host_name(), ctx.paths.hub_file().display());
                missing.push(doctor::hub_file_finding(at, &file, &host));
            }
            let state = match ctx.state().await {
                Ok(s) => s,
                Err(e) => {
                    if *json {
                        println!("{}", serde_json::to_string_pretty(&missing)?);
                    } else if !missing.is_empty() {
                        print!("{}", ui::doctor(&missing, &[]));
                    }
                    return Err(e);
                }
            };
            // The `worktree.procs` records are already vetted at publish: a pid a live
            // agent still owns was never recorded as killable (#449).
            let mut state = state;
            state.context = rotate::context_sizes(&state, &ctx.host_name(), &ctx.paths.dir, now);
            if time.allows(retire::MERGED_HEADS) {
                retire::count_saved_here(&mut state, &ctx.host_name(), now, &mut time);
            }
            let heavy = crate::fleet_config::machine_dir(&ctx.cli.instance)
                .map(|d| setup::heavy_limits(&d))
                .transpose()?
                .unwrap_or_default();
            // This machine's agents are looked at now; the others are as their hosts sampled them.
            let procs = scan::Procs::read();
            let looked = behind::look(&state, &ctx.host_name(), &procs);
            let guards = guards::look(&state, &ctx.host_name(), &ctx.paths.dir, &procs);
            let mut f = missing;
            f.extend(doctor::findings_with(&state, now, heavy));
            f.extend(doctor::behind_findings(&state, &looked));
            f.extend(guards.into_iter().filter_map(|(agent, seen)| {
                let detail = seen.words(&agent)?;
                Some(doctor::Finding {
                    kind: "guard",
                    subject: agent,
                    detail,
                })
            }));
            f.extend(
                starts::unrecorded(&ctx.paths.dir, &state, &ctx.host_name())
                    .into_iter()
                    .map(|(agent, why)| doctor::Finding {
                        kind: "record",
                        subject: agent,
                        detail: format!(
                            "no good record of how it was started ({why}): it cannot be put \
                             right or brought back"
                        ),
                    }),
            );
            // Only a program that runs the fleet's line before its commands is moved by it.
            let moved: Vec<&str> = state
                .agents
                .iter()
                .filter(|(_, a)| {
                    let program = a.kind.as_deref().and_then(program::Program::of);
                    program.is_some_and(|p| p.start.command_env.is_some())
                })
                .map(|(id, _)| id.as_str())
                .collect();
            f.extend(
                limits::never_held(&ctx.paths.dir, &moved)
                    .into_iter()
                    .map(|agent| doctor::Finding {
                        kind: "limit",
                        subject: agent.to_string(),
                        detail: format!(
                            "no command of {agent} has been in its group yet; if it has run \
                             commands since the limits went on, start it again or /clear"
                        ),
                    }),
            );
            f.extend(
                client::stalled_replay(&ctx.paths.spool()).map(|detail| doctor::Finding {
                    kind: "spool",
                    subject: ctx.host_name(),
                    detail,
                }),
            );
            update_restart::say(&mut f, &update_restart::read(&ctx.paths.dir));
            let host = ctx.host_name();
            let scanned = state.hosts.get(&host).and_then(|h| h.scanned_at);
            f.extend(scan_held::findings(&ctx.paths.dir, &host, scanned, now));
            let kept = ctx.paths.dir.join(retire::KEPT_DIR);
            f.extend(doctor::bundle_findings(&ctx.host_name(), &kept));
            // A gate `agent-fleet merge` runs here writes no `merge.requested`: seen only here.
            if let Some(d) = crate::fleet_config::machine_dir(&ctx.cli.instance) {
                for checkout in crate::fleet_config::registered(&d)?.into_values() {
                    if merge::gate_running(&checkout).await {
                        doctor::waits_for_merge(&mut f, &state, &ctx.host_name(), now);
                        break;
                    }
                }
            }
            if let Some(d) = crate::fleet_config::machine_dir(&ctx.cli.instance)
                && let Ok(Some(root)) = crate::fleet_config::coordinator_rotate_at_tokens(&d)
                && let Ok(lead) = crate::fleet_config::lead_rotate_at_tokens(&d)
            {
                let checkouts = crate::fleet_config::registered(&d).unwrap_or_default();
                let limit = |id: &str| match state.coordinator() == Some(id) {
                    true => root,
                    false => rotate::lead_limit(&state, id, lead, &checkouts),
                };
                f.extend(doctor::context_findings(&state, &limit));
                f.extend(doctor::unmet_limit_findings(&state, &limit));
            }
            if let Some(d) = crate::fleet_config::machine_dir(&ctx.cli.instance) {
                let onedev = forge::server_findings(&d).await;
                f.extend(onedev.into_iter().map(|(broken, subject, detail)| {
                    if broken {
                        doctor::Finding {
                            kind: "forge-broken",
                            subject,
                            detail,
                        }
                    } else {
                        doctor::Finding {
                            kind: "forge",
                            subject,
                            detail,
                        }
                    }
                }));
                f.extend(doctor::idle_findings(&d));
                f.extend(doctor::lead_findings(
                    &state,
                    &crate::fleet_config::leads(&d)?,
                ));
                f.extend(doctor::hold_findings(&state, &ctx.host_name(), &d, now));
                f.extend(doctor::tick_findings(
                    &state,
                    &ctx.host_name(),
                    &d,
                    &ctx.cli.instance,
                    now,
                ));
            }
            if let Some(d) = crate::fleet_config::machine_dir(&ctx.cli.instance)
                && let Some(sock) = cli::coordinator::herdr_socket().ok().map(mux::Mux::herdr)
            {
                let host = ctx.host_name();
                let instance = &ctx.cli.instance;
                f.extend(cli::coordinator::start_finding(&state, &host, instance, &d, &sock).await);
            }
            if let Some(d) = crate::fleet_config::machine_dir(&ctx.cli.instance) {
                f.extend(doctor::shipped_findings(&d, &ctx.cli.instance));
            }
            if let Some(d) = crate::fleet_config::machine_dir(&ctx.cli.instance) {
                let (host, data) = (ctx.host_name(), &ctx.paths.dir);
                let refused = rotate::refused_rotations(&state, &host, data, &d, now);
                let refused = refused.unwrap_or_default();
                let here = doctor::rotate_refused_here(refused, &f);
                f.extend(here);
            }
            let dir = crate::fleet_config::machine_dir(&ctx.cli.instance);
            f.extend(doctor::digest_findings(
                &state,
                &ctx.host_name(),
                dir.as_deref(),
                now,
            ));
            let listed = state.coordinator().is_some();
            f.extend(doctor::coordinator_seat_findings(&ctx.paths.dir, listed));
            f.extend(doctor::host_start_finding(&ctx.host_name(), &ctx.paths.dir));
            f.extend(doctor::free_lead_findings(&lead_watch::offered(
                &state,
                crate::fleet_config::machine_dir(&ctx.cli.instance).as_deref(),
            )));
            f.extend(idle_watch::findings(&state, &ctx.paths.dir));
            let waits = host::comeback_waits(&ctx.paths.dir);
            f.extend(doctor::comeback_findings(waits));
            let dir = crate::fleet_config::machine_dir(&ctx.cli.instance);
            // This instance's own multiplexer: herdr installed beside another is not in use.
            if let Some(dir) = dir
                && matches!(
                    crate::fleet_config::mux_kind(&dir),
                    Ok(crate::fleet_config::MuxKind::Herdr)
                )
            {
                if let Some(config) = scan::herdr_config() {
                    let on = crate::fleet_config::comeback_start(&dir);
                    f.extend(doctor::herdr_resume_finding(on, &config));
                }
                f.extend(doctor::unusable_names(
                    &state,
                    &ctx.host_name(),
                    mux::herdr_name_problem,
                ));
            }
            f.extend(doctor::grok_findings(setup::grok_here(&path)));
            f.extend(doctor::session_record_findings(&|k| std::env::var(k).ok()));
            f.extend(doctor::window_findings(&state, now));
            f.extend(doctor::host_program_findings(&state));
            f.extend(doctor::program_findings(
                program::local(),
                program::refused(),
            ));
            if let Some(base) = tmpdir::base()
                && time.allows("temp dirs")
            {
                f.extend(doctor::held_findings(&ctx.host_name(), &base));
                let mut found = doctor::tmp_findings(&state, &ctx.host_name(), &base);
                doctor::say_what_keeps(&mut found, &sweep::leftover::listed(&ctx.paths.dir));
                found.extend(sweep::leftover::summed(&ctx.paths.dir).map(doctor::leftover_finding));
                f.extend(found);
            }
            if time.allows("temp folders") {
                let temp_min = crate::fleet_config::machine_dir(&ctx.cli.instance)
                    .and_then(|d| crate::fleet_config::temp_min_bytes(&d).ok())
                    .unwrap_or(tempscan::TEMP_MIN);
                f.extend(doctor::temp_findings(
                    &state,
                    &ctx.host_name(),
                    temp_min,
                    &scan::Procs::read(),
                ));
            }
            if time.allows("scratchpads") {
                let machine = crate::fleet_config::machine_dir(&ctx.cli.instance);
                let checkouts = machine
                    .as_deref()
                    .map(crate::fleet_config::registered)
                    .transpose()
                    .map(|c| c.into_iter().flat_map(|c| c.into_values()).collect())
                    .map_err(|e| format!("connected repos: {e:#}"));
                f.extend(
                    doctor::scratchpad_findings(
                        &transcripts::scratch_root(),
                        doctor::SCRATCHPAD_MIN,
                        sweep::real_probe,
                        transcripts::config_dirs_here(checkouts, machine.as_deref()),
                    )
                    .await,
                );
            }
            if let Some(d) = crate::fleet_config::machine_dir(&ctx.cli.instance)
                && let Ok(c) = crate::fleet_config::registered(&d)
                && time.allows("connected repos")
            {
                f.extend(doctor::unknown_kind_findings(
                    &ctx.host_name(),
                    &c,
                    Some(&d),
                ));
                f.extend(doctor::class_findings(&c, Some(&d)));
                doctor::profile_findings(
                    &mut f,
                    &state,
                    &ctx.host_name(),
                    &c,
                    Some(&d),
                    tmpdir::home().as_deref(),
                    Utc::now(),
                );
                f.extend(doctor::stale_fleet_toml_findings(&c));
                let held = held_checkout::long_held(&ctx.paths.dir, &c, Utc::now()).await;
                f.extend(doctor::held_checkout_findings(held));
                f.extend(merge::rules::held_rule_findings(
                    &c,
                    &d,
                    writers::WRITERS_ON,
                ));
                let installed = std::env::var_os("BUN_INSTALL")
                    .map(std::path::PathBuf::from)
                    .or_else(|| {
                        Some(std::path::PathBuf::from(std::env::var_os("HOME")?).join(".bun"))
                    })
                    .map(|d| d.join("bin"));
                f.extend(doctor::bun_findings(&c, &path, installed.as_deref()));
                for repo in c.keys() {
                    if let Ok((rc, _)) = crate::fleet_config::find_for(&ctx.cli.instance, repo) {
                        f.extend(doctor::review_capacity(&state, repo, &rc, Utc::now()));
                        f.extend(doctor::seat_findings(&state, repo, &rc, Utc::now()));
                    }
                }
            }
            if time.allows("build folders") {
                f.extend(doctor::target_findings(
                    &state,
                    &ctx.host_name(),
                    doctor::TARGET_MAX,
                ));
            }
            if time.allows("browser tabs")
                && let Some(tabs) = doctor::browser_tabs(doctor::BROWSER_PORT)
            {
                let procs = scan::Procs::read();
                f.extend(doctor::browser_findings(
                    &tabs,
                    &procs,
                    &ctx.host_name(),
                    doctor::BROWSER_PORT,
                ));
                f.extend(doctor::browser_hot_findings(
                    &tabs,
                    &procs,
                    &ctx.host_name(),
                    doctor::BROWSER_PORT,
                    Utc::now(),
                ));
            }
            // `--apply` asks for the cleanup itself, so no budget skips it.
            if let Some(root) = cache::root()
                && (*apply || time.allows("caches"))
            {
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
            if let Some(config) = crate::fleet_config::machine_dir(&ctx.cli.instance) {
                let missing = remote_pane::missing(&config, &ctx.paths.dir);
                f.extend(doctor::panes_findings(&ctx.host_name(), missing));
            }
            let extra = doctor::extra_findings(&state, &ctx.host_name());
            let seen: std::collections::HashSet<String> =
                f.iter().map(|x| x.subject.clone()).collect();
            f.extend(extra.into_iter().filter(|x| !seen.contains(&x.subject)));
            let host = ctx.host_name();
            let trees = doctor::ownerless(&state, &host).into_iter();
            let mut trees = trees.map(|(_, w)| w.state.path.as_str());
            let others = match worktree::asks_other_fleets(&state, &mut trees) {
                true => tui::Fleet::other_states(&ctx).await,
                false => Ok(Vec::new()),
            };
            f.extend(doctor::ownerless_findings(&state, &host, &others));
            f.extend(connected::findings(&ctx.cli.instance, &ctx.paths.dir));
            f.extend(leftovers::findings(&state, &host, &ctx.paths.dir));
            f.extend(leftovers::old::findings(&state, &host, &ctx.paths.dir));
            f.extend(time.finding());
            // A live agent's marked process must never read ORPHAN: if one slipped a proof,
            // the finding says "fleet bug" and offers no kill (#449).
            doctor::self_check(&state, &ctx.host_name(), &mut f);
            if let Some(home) = std::env::var_os("HOME") {
                f.extend(doctor::devin_hooks(
                    &state,
                    &ctx.host_name(),
                    std::path::Path::new(&home),
                ));
                f.extend(doctor::devin_mail_hooks(
                    &state,
                    &ctx.host_name(),
                    std::path::Path::new(&home),
                ));
            }
            // Only from inside a herdr pane: that session's herdr is the one to compare with.
            if let (Some(sock), Some(session)) = (
                std::env::var_os("HERDR_SOCKET_PATH").map(PathBuf::from),
                agent_id::session_here(|k| std::env::var(k).ok()),
            ) && let Ok(list) =
                mux::herdr_call(&mux::Mux::herdr(sock), "agent.list", json!({})).await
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
            let gh = crate::forge::program();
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
                print!(
                    "{}{}",
                    ui::doctor(&f, &doctor::shared_files(&state)),
                    ui::heavy(&state, now)
                );
            }
        }
        Cmd::Migrate { .. } => return cli::tasks::migrate(&ctx).await,
        Cmd::Bench {
            events,
            concurrency,
        } => print!("{}", bench::run(*events, *concurrency).await?),
        Cmd::Proposal { .. } => return cli::writes::proposal(&ctx).await,
        Cmd::Priority {
            cmd: Some(cli::PriorityCmd::Before { project, before }),
            ..
        } => return cli::writes::project_before(&ctx, project, before.as_deref()).await,
        Cmd::Priority { json, cmd: None } => {
            let state = ctx.state().await?;
            if *json {
                let v = cli::priority::listed(&state, now);
                println!("{}", serde_json::to_string_pretty(&v)?);
            } else {
                let v = cli::priority::listed(&state, now);
                print!("{}", cli::priority::render(&v));
            }
        }
        Cmd::State { .. } => println!("{}", serde_json::to_string_pretty(&ctx.state().await?)?),
        Cmd::Ui { text: true, .. } => print!("{}", ui::board(&ctx.state().await?, now)),
        Cmd::Ui { url, link, .. } => {
            let hub = ctx.hub_in_use().await?;
            if *url {
                println!("{hub}/");
            } else if *link {
                cli::remote_board::link(&ctx, &hub).await?;
            } else {
                cli::remote_board::show(&ctx, &hub).await?;
            }
        }
        Cmd::Task { .. } => return cli::tasks::task(&ctx, now).await,
        Cmd::Goal { .. } => return cli::goals::goal(&ctx).await,
        Cmd::Goals { .. } => return cli::goals::goals(&ctx).await,
        Cmd::Decisions { .. } => return cli::tasks::decisions(&ctx, now).await,
        Cmd::DismissRed { .. } => return cli::merges::dismiss_red(&ctx).await,
        Cmd::Said { .. } => return cli::said::said(&ctx).await,
        Cmd::Pr { .. } => return cli::prs::pr(&ctx).await,
        Cmd::Dep { .. } => return cli::tasks::dep(&ctx).await,
        Cmd::Block { .. } => return cli::tasks::block(&ctx).await,
        Cmd::Hook { .. } | Cmd::Worktree { .. } | Cmd::LowerCheck { .. } => {
            unreachable!("handled before the context")
        }
        Cmd::Gate { .. } => return cli::gate::gate(&ctx).await,
        Cmd::Kill { .. } => return cli::kill::run(&ctx, now).await,
        Cmd::Keep { .. } => return cli::teardown::keep(&ctx, now).await,
        Cmd::TakeIn { .. } => cli::take_in::run(&ctx).await?,
        Cmd::HandOver { .. } => return cli::handover::run(&ctx).await,
        Cmd::Run {
            heavy,
            detach,
            list,
            cmd,
        } => {
            use std::os::unix::process::CommandExt;
            if *list {
                let rule = match crate::fleet_config::machine_dir(crate::client::DEFAULT_INSTANCE) {
                    Some(d) => crate::fleet_config::heavy_config(&d)?,
                    None => None,
                };
                let Some(rule) = rule else {
                    println!("no [heavy] in the machine's fleet.toml: a heavy job runs at once");
                    return Ok(());
                };
                let root = crate::heavy::data_root(&ctx.paths.dir, &ctx.cli.instance);
                let now = chrono::Utc::now().timestamp();
                for line in crate::heavy::list(&root, &rule, &crate::heavy::measure(), now)? {
                    println!("{line}");
                }
                return Ok(());
            }
            let (prog, args) = cmd
                .split_first()
                .context("agent-fleet run -- <command> [args…]")?;
            // `--heavy` queues on the machine's `[heavy]` rule; with no section set it runs at
            // once. The queue dir sits at the data root, shared by every instance here — so
            // the section is read from the root config dir, not this instance's: an
            // instance without it would queue marks nobody else's waiters could see.
            let heavy_rule = if *heavy {
                match crate::fleet_config::machine_dir(crate::client::DEFAULT_INSTANCE) {
                    Some(d) => crate::fleet_config::heavy_config(&d)?,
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
            // A heavy job runs below the person's own programs (#2367).
            let lower = *heavy && crate::fleet_config::lowers();
            let command = || crate::platform::class_command(prog.as_ref(), lower);
            // The admitted job's processes carry the token its running mark records.
            let token = ulid::Ulid::new().to_string();
            // The name the queue ranks its ticket by (`priority`): no hub is asked.
            let who = match &heavy_rule {
                Some(_) => ctx.me().await.map(|a| a.id).unwrap_or_default(),
                None => String::new(),
            };
            if !*detach {
                // Foreground: `exec` the command after admission — inherited stdio, the
                // command's own exit code. The job's mark is this process's pid.
                let mut c = command();
                seat::hand_on(&mut c);
                if let Some(rule) = &heavy_rule {
                    let scope = crate::heavy::scope(cmd);
                    let cwd = std::env::current_dir()?;
                    let mut register = || Ok(std::process::id());
                    crate::heavy::admit(
                        &queue(),
                        rule,
                        &crate::heavy::Asking {
                            scope: &scope,
                            cwd: cwd.to_string_lossy().as_ref(),
                            who: &who,
                            token: &token,
                        },
                        &crate::heavy::measure,
                        &mut register,
                    )?;
                    c.env(crate::heavy::ENV, &token);
                }
                let e = c.args(args).exec();
                return Err(anyhow::Error::from(e).context(format!("run {prog}")));
            }
            // The job is started before it is recorded.
            ctx.hubs()?;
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
            let mut c = command();
            seat::hand_on(&mut c);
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
                        &crate::heavy::Asking {
                            scope: &scope,
                            cwd: cwd.to_string_lossy().as_ref(),
                            who: &who,
                            token: &token,
                        },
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
            limits::note_job(&ctx.paths.dir, pid, started, &actor.id);
            // Its own session, which outlives the leader (#470); only when it is one.
            let sid = leader.and_then(|p| p.sid).filter(|&s| s == pid);
            let record = detached_record(ctx.host_name(), pid, &actor.id, cmd, started, sid);
            let body = Known::ProcessDetached(record);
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
        Cmd::Wait { .. } => return cli::tasks::wait(&ctx).await,
        Cmd::Ask { .. } => return cli::tasks::ask(&ctx, now).await,
        Cmd::HandIn { .. } => return cli::chat::hand_in(&ctx, now).await,
        Cmd::Follow { .. } => return cli::chat::follow(&ctx).await,
        Cmd::Role {
            agent,
            level,
            lead,
            domain,
            clear,
            leads,
            no_longer_leads,
        } => {
            if leads.is_some() || no_longer_leads.is_some() {
                let (named, ended) = (leads.as_deref(), no_longer_leads.as_deref());
                return cli::writes::project_lead(&ctx, agent, named, ended, now).await;
            }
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
        Cmd::Restart { .. } => return cli::teardown::restart(&ctx).await,
        Cmd::Verdict { .. } => return cli::merges::verdict(&ctx).await,
        Cmd::Reviewer { .. } => return cli::merges::name_reviewer(&ctx).await,
        Cmd::ReviewPosted { .. } => return cli::merges::review_posted(&ctx).await,
        Cmd::Merge { .. } => return cli::merges::merge(&ctx).await,
        Cmd::Read { .. } => return cli::tells::read(&ctx).await,
        Cmd::Sent { .. } => return cli::tells::sent(&ctx).await,
        Cmd::Broadcast { .. } => return cli::tells::broadcast(&ctx).await,
        Cmd::Tell { .. } => return cli::tells::tell(&ctx).await,
    }
    Ok(())
}

/// What `rename` says of the label herdr shows for the agent's workspace (#1503): why it stays,
/// or `None` when it moves too. An agent on another host, or a herdr that cannot be asked from
/// here, gets the rule.
async fn workspace_note(host_name: &str, from: &str, new: &str, pane: &str) -> Option<String> {
    let asked = async {
        let mut id = from.strip_prefix("agent:")?.split('/');
        let (host, session, old) = (id.next()?, id.next()?, id.next()?);
        if host != host_name {
            return None;
        }
        let own = std::path::PathBuf::from(std::env::var_os("HERDR_SOCKET_PATH")?);
        let own_session = agent_id::session_here(|k| std::env::var(k).ok())?;
        let mux = mux::Mux::herdr(kill::session_socket(&own, &own_session, session)?);
        host::label_move(&mux, pane, old, new).await.ok()
    };
    match tokio::time::timeout(std::time::Duration::from_secs(2), asked).await {
        Ok(Some(Some(host::LabelMove::Keep(why)))) => Some(format!("On herdr {why}.")),
        Ok(Some(_)) => None,
        Ok(None) | Err(_) => Some(
            "On herdr its workspace takes the new name too, unless another agent is in it or someone chose its label.".into(),
        ),
    }
}

/// The up agent whose short name is `name`.
fn up_named(s: &State, name: &str) -> Result<String> {
    // A name a rename or a succession replaced still names its agent (#711, #1356).
    match s.agents_named(name).as_slice() {
        [one] => Ok((*one).clone()),
        [] => bail!("no agent named {name} is up (see `agent-fleet ps`)"),
        many if many.iter().any(|id| short(id) != name) => bail!(
            "{name} was renamed in more than one session: {}",
            many.iter()
                .map(|s| s.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        ),
        many => bail!(
            "{name} is ambiguous: {}",
            many.iter()
                .map(|s| s.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        ),
    }
}

/// The daemon's output goes to its own file from here on, when `[log]` says so. A fault in that
/// is said, and the daemon goes on as it was.
fn log_to_file(what: &str, ctx: &Ctx) {
    let Some(dir) = fleet_config::machine_dir(&ctx.cli.instance) else {
        return;
    };
    let on = fleet_config::log_config(&dir).and_then(|c| {
        if c.file {
            let max = c.max_mb.max(1) << 20;
            let keep = std::time::Duration::from_secs(c.keep_days.max(1) * 24 * 3600);
            daemon_log::start(what, &ctx.paths.dir, max, keep)?;
        }
        Ok(())
    });
    if let Err(e) = on {
        eprintln!("agent-fleet {what}: [log]: {e:#}; going on without the file");
    }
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
            answer_by: None,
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

/// Whether a process has ended: no such pid, or a zombie its parent has yet to reap. Asked of
/// `kill` and `ps`, which answer on every system the tests run on.
#[cfg(test)]
fn gone(pid: u32) -> bool {
    // SAFETY: signal 0 only probes.
    if unsafe { libc::kill(pid as libc::pid_t, 0) } != 0 {
        return std::io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH);
    }
    let state = ps(pid, "stat=");
    // Nothing: it was reaped since the probe.
    state.is_empty() || state.starts_with('Z')
}

#[cfg(test)]
fn ps(pid: u32, columns: &str) -> String {
    let out = std::process::Command::new("ps")
        .args(["-o", columns, "-p", &pid.to_string()])
        .output()
        .expect("ps runs");
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

/// Waits until a child just started is seen under `name`: on a Mac `spawn` can return before the
/// new program's arguments are in place.
#[cfg(test)]
#[track_caller]
fn wait_named(pid: u32, name: &str) {
    let began = std::time::Instant::now();
    loop {
        let seen = crate::platform::glance(pid).map(|g| g.name);
        if seen.as_deref() == Some(name) {
            return;
        }
        let waited = began.elapsed();
        assert!(waited.as_secs() < 60, "{pid} is {seen:?}, not {name}");
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
}

/// Waits until a killed process is [`gone`]. A loaded machine can take seconds to give it the
/// processor it needs to end (#2432).
#[cfg(test)]
#[track_caller]
fn wait_gone(pid: u32) {
    if let Err(still) = gone_within(pid, std::time::Duration::from_secs(60)) {
        panic!("{still}");
    }
}

#[cfg(test)]
fn gone_within(pid: u32, bound: std::time::Duration) -> Result<(), String> {
    let since = std::time::Instant::now();
    while !gone(pid) {
        if since.elapsed() > bound {
            return Err(format!(
                "{pid} still runs after {:?} (pid, parent, state, nice, waits in, command): {}",
                since.elapsed(),
                ps(pid, "pid=,ppid=,stat=,ni=,wchan=,args=")
            ));
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    Ok(())
}

#[cfg(test)]
#[test]
fn a_live_process_is_not_gone_and_a_killed_one_is_before_it_is_reaped() {
    let mut child = std::process::Command::new("sleep")
        .arg("30")
        .spawn()
        .unwrap();
    let pid = child.id();
    let still = gone_within(pid, std::time::Duration::from_millis(200)).unwrap_err();
    assert!(still.contains("sleep 30"), "{still}");
    child.kill().unwrap();
    wait_gone(pid);
    child.wait().unwrap();
    assert!(gone(pid));
}

/// The `proc.detached` record of a `run --detach`: its command line cut for the log (#2663).
fn detached_record(
    host: String,
    pid: u32,
    agent: &str,
    cmd: &[String],
    started: DateTime<Utc>,
    sid: Option<u32>,
) -> ProcessDetached {
    ProcessDetached {
        host,
        pid,
        agent: agent.into(),
        cmd: Some(short_cmd::ShortCmd::of(&cmd.join(" "))),
        started: Some(started),
        sid,
        confirmed: false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_detached_job_is_recorded_without_its_arguments() {
        let cmd = ["bun", "run", "dev", "--token=s3cret"].map(String::from);
        let record = detached_record("h".into(), 7, "agent:h/s/a", &cmd, Utc::now(), None);
        let written = serde_json::to_string(&Known::ProcessDetached(record)).unwrap();
        assert!(written.contains(r#""cmd":"bun run dev""#), "{written}");
        assert!(!written.contains("s3cret"), "{written}");
    }

    #[test]
    fn host_takes_the_default_session_only_inside_herdr() {
        use crate::fleet_config::MuxKind::{Herdr, Orca, Tmux};
        let pane = |k: &str| (k == "HERDR_SOCKET_PATH").then(|| "/h/herdr.sock".to_string());
        let outside = |_: &str| None;
        let sock = Some(std::path::Path::new("/h/herdr.sock"));
        let run = |kind, socket, var: &dyn Fn(&str) -> Option<String>| {
            host_session(None, kind, socket, var).map_err(|e| e.to_string())
        };
        assert_eq!(run(Herdr, sock, &pane).as_deref(), Ok("default"));
        let other = Some(std::path::Path::new("/other/herdr.sock"));
        for refused in [
            run(Herdr, sock, &outside),
            run(Herdr, other, &pane),
            run(Tmux, sock, &pane),
            run(Orca, None, &pane),
        ] {
            assert!(refused.unwrap_err().contains("--session <name>"));
        }
        let given = host_session(Some("s".into()), Tmux, None, outside);
        assert_eq!(given.unwrap(), "s");
    }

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
        assert_eq!(fleets[0].hub_in_use().await.unwrap(), "http://127.0.0.1:9");
        assert_eq!(fleets[1].hub_in_use().await.unwrap(), "http://127.0.0.1:19");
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
