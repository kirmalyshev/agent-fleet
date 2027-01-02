//! The coordinator's commands: `init`, `repo add`/`ls` and the bare `coordinator` (the machine
//! config, before any context), `coordinator rotate` (hand the role to a fresh session) and
//! `coordinator tick` (wake the coordinator only on change).

use crate::program::start::{Coordinator, Fit, Guard, coordinates, found, proved};
use crate::*;
use std::io::IsTerminal as _;
use std::path::PathBuf;

/// The end of `init`: what an agent that installs for somebody tells them (#1419). Printed to
/// everyone; who runs `init` is not detected.
fn for_the_person(instance: &str) -> String {
    let text = format!(
        "\nInstalling for somebody? Bring them to the web board, not the TUI. Tell them:\n  \
         1. The board: run `agent-fleet ui` for them: on their computer it opens their browser, signed \
         in, and prints no token. Do not hand over the bare address of `agent-fleet ui --url`: that \
         page asks for a token. Where you cannot open the board for them, give them the address of \
         `agent-fleet ui --link`, to open on the computer where the fleet runs: it works once, for \
         10 minutes.\n  \
         2. Inbox: agents ask you their questions there.\n  \
         3. Panes: you talk to the coordinator and the leads there.\n  \
         4. An agent on an issue, from a herdr pane in the repository's checkout: \
         agent-fleet spawn owner/repo#123 --as agent:<machine>/<session>/me (the machine's hostname, the herdr session)\n  \
         5. The guide: https://github.com/kirmalyshev/agent-fleet/blob/main/docs/GUIDE.md\n\
         Board on another machine than theirs? The hub on your own server:\n{}\n",
        crate::cli::remote_board::STEPS
    );
    crate::cli::remote_board::in_fleet(&text, instance)
}

/// `init` and `repo`: the instance's config dir only; no hub.
pub(crate) async fn machine_config(cli: &Cli) -> Result<()> {
    let (cmd, instance) = (&cli.cmd, cli.instance.as_str());
    let dir = crate::fleet_config::machine_dir(instance)
        .context("no user config dir; set AGENT_FLEET_CONFIG_DIR")?;
    match cmd {
        Cmd::Init => {
            let found = setup::kinds_on_path();
            for (p, wrote) in setup::init(&dir, &found)? {
                let what = if wrote { "wrote" } else { "kept the existing" };
                println!("{what} {}", p.display());
            }
            for stale in crate::shipped::stale(&dir) {
                println!("{}", stale.line(instance));
            }
            if let Some(block) = setup::missing_grok_block(&dir, &found) {
                println!(
                    "\nGrok Build is here and fleet.toml has no profile for it. Add this block to \
                     {}:\n\n{block}\n",
                    dir.join("fleet.toml").display()
                );
            }
            if found.is_empty() {
                println!(
                    "no agent program ({}) on PATH: every profile is in; keep the ones you use",
                    crate::program::offered().join(", ")
                );
            } else {
                println!("profiles: {}", found.join(", "));
            }
            let path = std::env::var_os("PATH").unwrap_or_default();
            let missing = setup::missing(&path, crate::fleet_config::mux_kind(&dir).ok());
            if !missing.is_empty() {
                println!("\nMissing on this machine:");
                for (_, line) in missing {
                    println!("  {line}");
                }
            }
            println!(
                "\nNext: agent-fleet setup, in your repository's checkout. It starts the hub, \
                 the host and the coordinator, and opens the board.\n\
                 To tell the agents your own rules, write them into rules.md; brief.md and \
                 coordinator.md are the program's and are renewed with it."
            );
            print!("{}", for_the_person(instance));
            let found = setup::terminal_skills(&setup::user_skill_dirs());
            print!("{}", setup::skills_report(&found));
        }
        Cmd::Repo {
            cmd:
                RepoCmd::Add {
                    repo,
                    dir: co,
                    no_forge,
                    forge,
                    url,
                    required_jobs,
                },
        } => {
            let co = match co {
                Some(d) => d.clone(),
                None => std::env::current_dir()?,
            };
            let asked = on_server(&dir, repo, &co, *no_forge, forge, url, required_jobs)?;
            let no_forge = *no_forge || asked == OnForge::None;
            let server = match &asked {
                OnForge::Server(s) => Some(s),
                _ => None,
            };
            let (top, changed) = setup::add_on(&dir, repo, &co, no_forge, server)?;
            let what = if changed {
                "connected"
            } else {
                "already connected:"
            };
            println!("{what} {repo} {}", top.display());
            // Said now, not when the first task fails to start (#3344).
            if let Ok((cfg, _)) = crate::fleet_config::load_in(&top, Some(&dir))
                && let Some(command) = crate::lean::every_claude_asks(&cfg, &top)
            {
                println!("{}", crate::lean::trust_sentence(repo, &top, &command));
            }
            match crate::forge::to_ask(repo) {
                crate::forge::Forge::GitHub => {
                    let path = std::env::var_os("PATH").unwrap_or_default();
                    for (program, line) in setup::missing(&path, None) {
                        if program == "gh" {
                            println!("{line}");
                        }
                    }
                }
                crate::forge::Forge::None => println!(
                    "no forge: no pull requests, issues or checks. A worker reports the sha it pushed, and its lead merges it with git"
                ),
                crate::forge::Forge::Elsewhere => {}
            }
            if let Some(line) = crate::cli::onboard::merges_of_added(&dir, repo, &top) {
                println!("{line}");
            }
            let found = setup::terminal_skills(&setup::project_skill_dirs(&top));
            print!("{}", setup::skills_report(&found));
            let scripts = crate::repo_scripts::check_all(&top, Some(&dir)).await;
            print!("{}", crate::repo_scripts::report(repo, &scripts));
            // The server is asked at once, as `doctor` asks it.
            if let Some(entry) = setup::server_entry(&dir, repo)? {
                let found = crate::forge::entry_findings(repo, entry).await;
                for (broken, _, what) in &found {
                    let mark = if *broken { "! " } else { "" };
                    println!("{mark}{what}");
                }
                if found.iter().any(|(broken, ..)| *broken) {
                    bail!("{repo} is connected, and something is still to do: see the ! line");
                }
            }
        }
        Cmd::Coordinator { program, pane, .. } => {
            let prompt = setup::coordinator_prompt(&dir)?;
            for stale in crate::shipped::stale(&dir) {
                eprintln!("agent-fleet: {}", stale.line(instance));
            }
            let Some(program) = program else {
                print!("{prompt}");
                return Ok(());
            };
            let attempt = std::env::var(crate::seat::ATTEMPT_ENV).ok();
            let data = crate::client::Paths::resolve(instance)?.dir;
            crate::seat::refuse_start_by_command(&data, attempt.as_deref())?;
            if rotate::start_under_way(&dir) {
                bail!(HOST_STARTS);
            }
            if let Some(why) = root_elsewhere(cli).await {
                bail!("{why}");
            }
            // Resolved before the start, and absolute: the program starts in another folder.
            let folder = rotate::coordinator_folder(&dir)?;
            let dir = std::path::absolute(&dir)?;
            let of = crate::program::Program::of(program);
            let asks = of.is_some_and(|p| p.start.proof.is_some());
            if let (Some(pane), true) = (pane, asks) {
                if let Fit::Refused(why) = coordinates(program) {
                    bail!("{why}");
                }
                let line = super::onboard::typed_command(instance, &["coordinator", program])?;
                let sock = mux::Mux::herdr(herdr_socket()?);
                let wait = &super::coordinator_pane::WAIT;
                let session = crate::agent_id::session_here(|k| std::env::var(k).ok());
                let session = session.context("no herdr session here")?;
                let id = format!("agent:{}/{session}/{COORDINATOR}", host_name(cli));
                let file = found(program, &Default::default(), None);
                let checked = crate::pane_setup::Checked {
                    word: of.map_or("", |p| p.process),
                    file: file.with_context(|| format!("{program} is not on this PATH"))?,
                    bin: crate::tmpdir::bin(&id).context("no scratch folder for the agent")?,
                    // The command asks in that shell, with its own.
                    vars: &[],
                };
                return super::coordinator_pane::start(
                    &sock,
                    pane,
                    program,
                    &line,
                    COORDINATOR,
                    folder.as_deref(),
                    &checked,
                    wait,
                )
                .await;
            }
            // Where it will work: the folder of the machine's file, else this one.
            let here = || std::env::current_dir().unwrap_or_default();
            let works_in = folder.clone().unwrap_or_else(here);
            // Before the prompt and the settings are written.
            if of.is_some_and(|p| matches!(p.start.guard, Guard::OnStart(None))) {
                crate::lean::guard::admitted(None).await?;
            }
            let mut argv = setup::coordinator_argv(
                program,
                &dir,
                prompt,
                pane.as_deref().map(|p| (p, COORDINATOR)),
                &works_in,
            )?;
            if program == "cursor"
                && let Some(why) =
                    std::env::var_os("PATH").and_then(|p| setup::cursor_is_grok_now(&p))
            {
                bail!("coordinator cursor: {why}");
            }
            if let Fit::Warned(why) = coordinates(program) {
                eprintln!("warning: {why}");
            }
            if let Some(proof) = of.and_then(|p| p.start.proof) {
                // It becomes this process, so it gets what this one has.
                let told = own_variables(proof.env, |v| std::env::var_os(v))?;
                // What was asked is what starts: the same file, by its full path.
                let file = found(program, &Default::default(), None);
                let own = before_prompt(own_args(&argv, false));
                let (at, env) = (works_in.to_string_lossy(), Default::default());
                let more = proved(program, file.clone(), Some(told), own, &at, &env, &[]).await?;
                let end = own.len() + 1;
                argv.splice(end..end, more);
                if let Some(file) = file {
                    argv[0] = file.to_string_lossy().into_owned();
                }
            }
            let own = own_args(&argv, pane.is_some());
            if crate::fleet_config::registered(&dir)?.is_empty() {
                eprintln!(
                    "no connected repositories yet: `agent-fleet repo add <owner/repo>` in a checkout"
                );
            }
            // Only one in a herdr pane is an agent of the fleet.
            let here = pane.clone().or_else(|| std::env::var("HERDR_PANE_ID").ok());
            if here.is_some()
                && let Some(session) = crate::agent_id::session_here(|k| std::env::var(k).ok())
            {
                let id = format!("agent:{}/{session}/{COORDINATOR}", host_name(cli));
                let args = of.map_or(&[][..], |p| recorded(p.start.coordinator, own));
                let cwd = std::env::current_dir().unwrap_or_default();
                let at = folder.as_deref().unwrap_or(&cwd);
                match crate::client::Paths::resolve(instance) {
                    Ok(p) => {
                        note_start_by_hand(&p.dir, &dir, &id, || {
                            starts::coordinator(&p.dir, &id, program, args, at)
                        })?;
                    }
                    Err(e) => eprintln!("agent-fleet: no record of this start: {e:#}"),
                }
            }
            crate::typed::note_openings(&data, &argv);
            let Some(pane) = pane else {
                use std::os::unix::process::CommandExt;
                let mut start = std::process::Command::new(&argv[0]);
                if let Some(folder) = &folder {
                    start.current_dir(folder);
                }
                let err = start.args(&argv[1..]).exec();
                return Err(anyhow::Error::new(err).context(format!("start {}", argv[0])));
            };
            if let Some(folder) = &folder {
                let sock = mux::Mux::herdr(herdr_socket()?);
                rotate::folder_reachable(&sock, pane, folder, program).await?;
                rotate::enter_folder(&sock, pane, folder, rotate::CD_WAIT).await?;
            }
            let st = std::process::Command::new(&argv[0])
                .args(&argv[1..])
                .status()
                .with_context(|| format!("start {}", argv[0]))?;
            if !st.success() {
                bail!("{} {st}", argv.join(" "));
            }
            // herdr starts it unnamed (#402): without the name its tells are signed by the pane.
            let st = std::process::Command::new("herdr")
                .args(["agent", "rename", pane, COORDINATOR])
                .status()
                .context("herdr agent rename")?;
            if !st.success() {
                bail!("started, but not named: herdr agent rename {pane} {COORDINATOR} {st}");
            }
        }
        Cmd::Repo { cmd: RepoCmd::Ls } => {
            for (repo, co) in crate::fleet_config::registered(&dir)? {
                let said = if co.is_dir() {
                    crate::repo_scripts::word(
                        &crate::repo_scripts::check_all(&co, Some(&dir)).await,
                    )
                } else {
                    "(missing)"
                };
                println!("{repo:<30} {}  {said}", co.display());
            }
        }
        Cmd::Repo {
            cmd: RepoCmd::Rules { repo },
        } => {
            let all = crate::fleet_config::registered(&dir)?;
            let asked = |slug: &str| repo.as_deref().is_none_or(|r| r.eq_ignore_ascii_case(slug));
            if let Some(r) = repo
                && !all.keys().any(|k| asked(k))
            {
                bail!("{r} is not connected: agent-fleet repo ls lists those that are");
            }
            for (slug, co) in all.iter().filter(|(slug, _)| asked(slug)) {
                if !co.is_dir() {
                    println!("{slug}: its checkout {} is missing", co.display());
                    continue;
                }
                let (found, why) =
                    crate::merge::rules::report(&dir, slug, co).with_context(|| slug.clone())?;
                if let Some(why) = why {
                    println!("{slug}: its fleet.toml is read alone, without the machine's: {why}");
                }
                match found.is_empty() {
                    true => println!("{slug}: nothing differs"),
                    false => println!("{slug}:"),
                }
                for d in found {
                    println!("  {d}");
                }
            }
        }
        Cmd::Repo {
            cmd: RepoCmd::Sample { print, write, .. },
        } => {
            use crate::repo_scripts::Script;
            if let Some(which) = print {
                let text = match which.as_str() {
                    "ready" => Script::Ready.sample(),
                    "retire" => Script::Retire.sample(),
                    "clean" => Script::Clean.sample(),
                    "left" => Script::Left.sample(),
                    _ => crate::repo_scripts::BRIEF,
                };
                print!("{text}");
            } else if *write {
                let cwd = std::env::current_dir()?;
                let Some(top) = crate::scan::repo_of(&cwd.to_string_lossy()).await else {
                    bail!("not in a git checkout");
                };
                let written = crate::repo_scripts::write(std::path::Path::new(&top))?;
                for path in &written {
                    println!("wrote {path}");
                }
                println!(
                    "A script counts once it is filled in, its `agent-fleet:sample` line is gone \
                     and it is committed on the default branch."
                );
            }
        }
        _ => unreachable!(),
    }
    Ok(())
}

/// `repo check [owner/repo]`: the connected repositories of this machine's fleet.toml, and the
/// checkout one stands in, which a host may serve through `--repo` alone. It only looks.
pub(crate) async fn repo_check(ctx: &Ctx, one: Option<String>) -> Result<()> {
    let dir = crate::fleet_config::machine_dir(&ctx.cli.instance)
        .context("no user config dir; set AGENT_FLEET_CONFIG_DIR")?;
    let registered = crate::fleet_config::registered(&dir)?;
    let cwd = std::env::current_dir()?;
    let here = scan::repo_of(&cwd.to_string_lossy()).await.and_then(|top| {
        let top = PathBuf::from(top);
        Some((crate::fleet_config::slug_of(&top)?, top))
    });
    let stands = here.clone();
    let repos = crate::repo_scripts::to_check(registered, here, one.as_deref());
    if let Some(one) = one.as_deref().filter(|_| repos.is_empty()) {
        // Asked only now: a hub that does not answer says nothing of who serves it.
        let state = ctx.state_to_show().await.ok();
        let host = state.and_then(|s| {
            let serves = |repos: &[String]| repos.iter().any(|r| r == one);
            (s.hosts.into_iter()).find_map(|(host, h)| serves(&h.repos).then_some(host))
        });
        match host {
            Some(host) => bail!(
                "{one} is not here: host {host} serves it (through `--repo` or its own \
                 fleet.toml). Run `agent-fleet repo check` in its checkout there"
            ),
            None => bail!("{one} is not connected (`agent-fleet repo add`)"),
        }
    }
    for (repo, co) in repos {
        println!("{repo}  {}", co.display());
        let scripts = crate::repo_scripts::check_all(&co, Some(&dir)).await;
        print!("{}", crate::repo_scripts::report(&repo, &scripts));
        print!("{}", crate::repo_scripts::long_scripts(&co));
        print!("{}", crate::repo_scripts::new_scripts(&co));
        // A pull request's scripts are in the worktree one stands in, not the connected checkout.
        if let Some((_, top)) = stands.as_ref().filter(|(r, top)| *r == repo && *top != co) {
            print!("{}", crate::repo_scripts::new_scripts(top));
        }
    }
    Ok(())
}

const HOST_STARTS: &str = "the host is starting a new coordinator right now, in a workspace of its \
    own: nothing was started. Look again in some minutes";

/// Notes a start by hand, then looks once more whether the host began one: the host looks for the
/// note after it began, so one of the two always sees the other (#3163).
fn note_start_by_hand(
    data: &std::path::Path,
    cfg_dir: &std::path::Path,
    id: &str,
    note: impl FnOnce(),
) -> Result<()> {
    let before = starts::read(data, id);
    note();
    if rotate::start_under_way(cfg_dir) {
        starts::put_back(data, id, before);
        bail!(HOST_STARTS);
    }
    Ok(())
}

/// The socket the `herdr` CLI talks to from here.
pub(crate) fn herdr_socket() -> Result<std::path::PathBuf> {
    if let Some(s) = std::env::var_os("HERDR_SOCKET_PATH") {
        return Ok(s.into());
    }
    let out = std::process::Command::new("herdr")
        .args(["status", "server", "--json"])
        .output()
        .context("herdr status server")?;
    let got: serde_json::Value =
        serde_json::from_slice(&out.stdout).context("herdr status server --json")?;
    got["socket"]
        .as_str()
        .map(Into::into)
        .context("herdr status server names no socket")
}

/// Why no coordinator is started by hand here: one is up or starting on another computer
/// (#2494). `None` also when the hub cannot be asked in time: it refuses the role then.
async fn root_elsewhere(cli: &Cli) -> Option<String> {
    let paths = crate::client::Paths::resolve(&cli.instance).ok()?;
    let token_file = cli.token_file.clone().unwrap_or_else(|| paths.token());
    let token = crate::client::read_token(&token_file).ok()?;
    let url = (cli.hub.clone()).or_else(|| paths.hub_url(&cli.instance))?;
    let client = crate::client::Client::new(&url, token, paths.spool());
    let asked = tokio::time::timeout(std::time::Duration::from_secs(5), client.state());
    let state = asked.await.ok()?.ok()?;
    state.second_root(&host_name(cli), chrono::Utc::now(), Some(&cli.instance))
}

/// What `doctor` finds of how this host's root coordinator was started (#1965). Nothing where
/// it cannot be known: no herdr answer, or `pane` holds another agent (another herdr session).
pub(crate) async fn start_finding(
    state: &State,
    host: &str,
    instance: &str,
    dir: &std::path::Path,
    sock: &mux::Mux,
) -> Option<doctor::Finding> {
    let root = state.coordinator()?;
    let agent = state.agents.get(root).filter(|a| a.host == host)?;
    let (pane, kind) = (agent.pane.as_deref()?, agent.kind.as_deref()?);
    if !crate::program::start::rotates(Some(kind)) {
        return None;
    }
    let ask = |method, params| async move {
        let call = crate::mux::herdr_call(sock, method, params);
        tokio::time::timeout(std::time::Duration::from_secs(5), call)
            .await
            .ok()?
            .ok()
    };
    let got = ask("agent.get", serde_json::json!({ "target": pane })).await?;
    if got["agent"]["name"].as_str() != root.rsplit('/').next() {
        return None;
    }
    let got = ask("pane.process_info", serde_json::json!({ "pane_id": pane })).await?;
    let info = &got["process_info"];
    let mut procs: Vec<_> = (info["foreground_processes"].as_array()?.iter())
        .filter_map(|p| {
            let argv: Vec<String> = serde_json::from_value(p["argv"].clone()).ok()?;
            let args = crate::restart::program_args(kind, &argv)?.to_vec();
            Some((p, args))
        })
        .collect();
    procs.sort_by_key(|(p, _)| p["pid"] != info["foreground_process_group_id"]);
    let (proc, args) = procs.first()?;
    let real = |p: &std::path::Path| std::fs::canonicalize(p).unwrap_or_else(|_| p.into());
    let settings = real(&dir.join("lean").join("fleet-settings.json"));
    let bare = !(args.windows(2))
        .any(|w| w[0] == "--settings" && real(std::path::Path::new(&w[1])) == settings);
    let at = proc["cwd"].as_str().map(PathBuf::from);
    let cwd = rotate::coordinator_folder(dir).ok().flatten();
    let stands = (at.as_deref().zip(cwd.as_deref())).filter(|(at, cwd)| real(at) != **cwd);
    doctor::coordinator_start_finding(host, instance, stands, bare)
}

/// What the detached finish child proved before its rotation attempt may start.
#[derive(Debug)]
struct RotationStart {
    state: State,
    session: String,
    handover: String,
    attempt: u32,
}

/// Record the replacement incarnation unless another writer already moved the rotation. A
/// table refusal means the race is over and the next read decides; an I/O error is real.
async fn complete_replacement_incarnation(dir: &std::path::Path, session: &str) -> Result<()> {
    let event = rotate::RotationEvent::NewIncarnation {
        session: session.to_string(),
    };
    match rotate::update_rotation(dir, &event).await {
        Ok(_) => {
            rotate::mark_handover_used(dir);
            Ok(())
        }
        Err(e) if e.downcast_ref::<rotate::RotationRefused>().is_some() => Ok(()),
        Err(e) => Err(e),
    }
}

/// Herdr already seeing an agent in the rotation's pane past durable `OldGone` is the
/// replacement, even before its `agent.up` folds: the host's check, on the same recorded pane.
/// Record that success unless another writer already moved the file.
async fn complete_pane_incarnation(
    dir: &std::path::Path,
    sock: &mux::Mux,
    rotation: &rotate::Rotation,
) -> Result<bool> {
    let rotate::Rotation::Rotating {
        attempt,
        session,
        step,
        pane,
        ..
    } = rotation
    else {
        return Ok(false);
    };
    if !matches!(step, rotate::Step::OldGone | rotate::Step::Starting { .. }) {
        return Ok(false);
    }
    // Past the old session's exit an unread pane may hold the replacement: refuse rather than
    // let the caller recover the attempt as failed. The host decides it after its grace.
    match rotate::holds_agent(sock, pane).await {
        Ok(true) => {}
        Ok(false) => return Ok(false),
        Err(e) => bail!("cannot read {pane} past the old session's exit; run again: {e:#}"),
    }
    let event = rotate::RotationEvent::Finish {
        attempt: *attempt,
        session: session.clone(),
        new_session: None,
    };
    match rotate::update_rotation(dir, &event).await {
        Ok(_) => {
            rotate::mark_handover_used(dir);
            Ok(true)
        }
        Err(e) if e.downcast_ref::<rotate::RotationRefused>().is_some() => Ok(false),
        Err(e) => Err(e),
    }
}

/// Report the dead-child recovery this reader just wrote. Only the reader owns that
/// transition — the host never sees the `Rotating` state again — so it must put the failure on
/// the fleet record itself.
async fn report_recovered_rotation(
    ctx: &Ctx,
    me: &Actor,
    state: &State,
    recovered: &rotate::RecoveredRotation,
) {
    let agent = if recovered.agent.is_empty() {
        me.id.clone()
    } else {
        recovered.agent.clone()
    };
    let failed = Known::RotateFailed(event::RotateFailed {
        agent: agent.clone(),
        reason: recovered.reason.clone(),
        session: Some(recovered.session.clone()),
        attempt: Some(recovered.attempt),
        at_shell: Some(recovered.at_shell),
    });
    if let Err(w) = ctx
        .write(Envelope::new(me.clone(), &ctx.cli.project, failed))
        .await
    {
        eprintln!("agent-fleet: rotate: write the recovered rotate.failed: {w:#}");
    }
    let how = rotate::after_recovery(recovered);
    let text = format!(
        "coordinator rotation of {agent} attempt {} failed: {}; {how}",
        recovered.attempt, recovered.reason
    );
    for to in rotate::failure_recipients(state, recovered.at_shell) {
        let body = Known::MsgSent(MsgSent {
            to: to.clone(),
            kind: "BLOCKED".into(),
            reference: "coordinator-rotate".into(),
            text: text.clone(),
            closes: Vec::new(),
            group: None,
            answer_by: None,
        });
        if let Err(w) = ctx
            .write(Envelope::new(me.clone(), &ctx.cli.project, body))
            .await
        {
            eprintln!("agent-fleet: rotate: tell {to} about the recovered rotation: {w:#}");
        }
    }
}

/// Why `me`, up in `session`, cannot start the next attempt over `current` once recovery ran:
/// the one check of both the `coordinator rotate` parent and its finish child.
fn refuse_unstartable(current: &rotate::Rotation, me: &str, session: &str) -> Result<()> {
    let attempt = current.last_attempt();
    match current {
        rotate::Rotation::Rotating {
            agent,
            pid,
            pid_started,
            started,
            ..
        } => {
            if rotate::rotation_holder_alive(*pid, *pid_started, *started) {
                bail!("rotation attempt {attempt} is already in flight");
            }
            if !(agent.is_empty() || agent == me) {
                bail!(
                    "rotation attempt {attempt} belongs to {agent}; its host must recover and report it"
                );
            }
            bail!("rotation attempt {attempt} is still owned by its finish process");
        }
        rotate::Rotation::Done {
            session: rotated, ..
        } if rotated == session => bail!(
            "rotation attempt {attempt} is done, but the fleet still sees {me} in the rotated session; run again once its new agent.up has folded"
        ),
        _ => Ok(()),
    }
}

/// A coordinator that is moved, or on its way, is not rotated: the pane would be taken from
/// under the move.
fn refuse_while_moved(data_dir: &std::path::Path) -> Result<()> {
    use crate::seat::{At, MayStart, Read, Seat};
    if matches!(
        crate::seat::read(data_dir),
        Read::Seat(Seat {
            at: At::Seated { .. },
            ..
        })
    ) {
        bail!(
            "the coordinator sits in a chat in T3 Code, and a chat is not rotated. For a fresh \
             one, in a terminal: `agent-fleet coordinator move --to herdr`, and once that is \
             done, `agent-fleet coordinator move --to t3code`"
        );
    }
    match crate::seat::may_start_coordinator(data_dir) {
        // A rotation replaces the coordinator and ends the old one with its own proof: it is how
        // one that went to the background is ended, so a note of it does not stop it (#2409).
        MayStart::Yes | MayStart::Unproved(_) => Ok(()),
        MayStart::No | MayStart::Unreadable(_) => {
            bail!("the coordinator is being moved, or sits in a chat: not rotating")
        }
    }
}

/// `coordinator forget`: a person's word that no earlier coordinator runs (#2409). An agent
/// could start a second one with it, so it takes a terminal and a typed yes.
pub(crate) fn forget(data_dir: &std::path::Path) -> Result<()> {
    crate::cli::coordinator_move::person_at_a_terminal()?;
    let Some(why) = crate::ended::unproved::refusal(data_dir) else {
        println!("nothing stands in the way of a coordinator: nothing was taken off");
        return Ok(());
    };
    println!("{why}");
    println!(
        "\nTake the record off only where no earlier coordinator runs: a second one beside it \
         would answer for the fleet twice. Type yes:"
    );
    let mut line = String::new();
    std::io::stdin().read_line(&mut line)?;
    if line.trim() != "yes" {
        bail!("nothing was taken off");
    }
    crate::ended::unproved::forget(data_dir)?;
    println!("taken off: a coordinator may be started again");
    Ok(())
}

/// The checks and the first state-write of the detached finish child. Everything here happens
/// before the attempt exists in the rotation file, so a failure has no `rotate.failed` shape:
/// the caller reports it as a tell instead.
async fn rotation_start(
    ctx: &Ctx,
    me: &Actor,
    dir: &std::path::Path,
    pane: &str,
    sock: &mux::Mux,
) -> Result<RotationStart> {
    let state = ctx.state().await?;
    rotate::refuse_unless_coordinator(&state, &me.id)?;
    let Some(session) = state.session_of(&me.id) else {
        bail!("{} is not up in the fleet state; not rotating", me.id);
    };
    let handover = rotate::read_handover(dir, std::time::SystemTime::now())?;
    let before = rotate::read_rotation(dir).await?;
    if rotate::is_replacement_incarnation(&before, &session) {
        complete_replacement_incarnation(dir, &session).await?;
    } else {
        complete_pane_incarnation(dir, sock, &before).await?;
    }
    let at_shell = rotate::pane_at_shell(sock, pane).await;
    let reportable = matches!(
        &before,
        rotate::Rotation::Rotating { agent, .. } if agent.is_empty() || agent == &me.id
    );
    if reportable && let Some(recovered) = rotate::recover_dead_rotation(dir, at_shell).await? {
        report_recovered_rotation(ctx, me, &state, &recovered).await;
    }
    let mut current = rotate::read_rotation(dir).await?;
    let stale_incarnation = match &current {
        rotate::Rotation::Nudged { session: old, .. }
        | rotate::Rotation::Vacant { session: old, .. }
        | rotate::Rotation::Failed { session: old, .. } => old != &session,
        _ => false,
    };
    if stale_incarnation {
        current = rotate::update_rotation(
            dir,
            &rotate::RotationEvent::NewIncarnation {
                session: session.clone(),
            },
        )
        .await?;
    }
    refuse_unstartable(&current, &me.id, &session)?;
    let attempt = current.last_attempt() + 1;
    let pid = std::process::id();
    let start = rotate::RotationEvent::Start {
        session: session.clone(),
        attempt,
        agent: me.id.clone(),
        pid,
        pid_started: rotate::process_started(pid),
        started: Utc::now(),
        handover: handover.clone(),
        pane: pane.to_string(),
    };
    // Under the seat's lock: a move's first write reads the rotation under it too, so that
    // one of the two is always seen by the other.
    let _held = crate::seat::lock(&ctx.paths.dir)?;
    refuse_while_moved(&ctx.paths.dir)?;
    if let Err(e) = rotate::update_rotation(dir, &start).await {
        bail!("the rotation state refused this attempt: {e:#}");
    }
    Ok(RotationStart {
        state,
        session,
        handover,
        attempt,
    })
}

/// The parent tells the coordinator that a failure comes back as a tell. Before `Start` there
/// is no attempt to put on `rotate.failed`, so the failure itself is the tell.
async fn report_rotation_start_failure(
    ctx: &Ctx,
    me: &Actor,
    log_path: &std::path::Path,
    err: &anyhow::Error,
) {
    let reason = format!("{err:#}");
    eprintln!("agent-fleet: rotate: {reason}");
    let text = format!(
        "coordinator rotate failed before a new attempt started: {reason}. If no rotation is in flight, write a fresh handover and run `agent-fleet coordinator rotate` again; log: {}",
        log_path.display()
    );
    let body = Known::MsgSent(MsgSent {
        to: COORDINATOR.into(),
        kind: "BLOCKED".into(),
        reference: "coordinator-rotate".into(),
        text,
        closes: Vec::new(),
        group: None,
        answer_by: None,
    });
    if let Err(w) = ctx
        .write(Envelope::new(me.clone(), &ctx.cli.project, body))
        .await
    {
        eprintln!("agent-fleet: rotate: tell the pre-start failure: {w:#}");
    }
}

async fn rotation_start_or_report(
    ctx: &Ctx,
    me: &Actor,
    dir: &std::path::Path,
    pane: &str,
    sock: &mux::Mux,
) -> Result<RotationStart> {
    let started = rotation_start(ctx, me, dir, pane, sock).await;
    if let Err(e) = &started {
        report_rotation_start_failure(ctx, me, &dir.join("coordinator-rotate.log"), e).await;
    }
    started
}

/// `coordinator rotate`'s acks: the ROTATE nudges to `me` still unread, which this session
/// acted on by rotating.
fn rotate_acks(
    s: &State,
    me: &Actor,
    project: &str,
    now: chrono::DateTime<chrono::Utc>,
) -> Vec<Envelope<Known>> {
    let mut acks: Vec<_> = read_acks(s, me, project, now)
        .into_iter()
        .filter(|a| {
            a.re.as_ref()
                .and_then(|id| s.mail.get(id).filter(|m| m.queued()).map(|m| &m.msg))
                .is_some_and(|m| m.kind == rotate::NUDGE_KIND)
        })
        .collect();
    // A nudge can be inside the root digest. Ack its own id, leaving unrelated tells for
    // the coordinator's normal `read` turn.
    acks.extend(
        s.mail
            .iter()
            .filter(|(_, m)| {
                m.msg.kind == rotate::NUDGE_KIND
                    && s.recipient(&m.msg.to) == Some(me.id.as_str())
                    && matches!(m.state(), crate::tell::MailState::Digested { .. })
                    && !m.msg.expired(now)
            })
            .map(|(id, _)| Envelope::new(me.clone(), project, Known::MsgRead(MsgRead {})).re(id)),
    );
    acks
}

/// What a tick writes with: the sealed host that started it, else this program's own token.
struct TickOut<'a> {
    ctx: &'a Ctx,
    /// What was not written, and why: such a tick did not complete (#3239).
    unwritten: std::sync::Mutex<Vec<String>>,
}

impl TickOut<'_> {
    async fn write(&self, what: &str, e: Envelope<Known>) -> Result<()> {
        let wrote = match tick::handed::host() {
            Some(host) => host.write(&e).await.map(|line| println!("{line}")),
            None => self.ctx.write(e).await.map(drop),
        };
        // A conflict is the hub's word that the fleet moved on meanwhile: nothing is broken.
        let moved_on = |e: &anyhow::Error| {
            e.downcast_ref::<crate::client::Refused>()
                .is_some_and(|r| r.status == reqwest::StatusCode::CONFLICT)
        };
        if let Err(e) = &wrote
            && !moved_on(e)
        {
            let line = format!("{what} not written: {e:#}");
            self.unwritten.lock().unwrap().push(line);
        }
        wrote
    }

    /// The first of what was not written, and how many there are.
    fn all_written(&self) -> Result<()> {
        let unwritten = self.unwritten.lock().unwrap();
        match unwritten.as_slice() {
            [] => Ok(()),
            [one] => bail!("{one}"),
            [first, rest @ ..] => bail!("{first}; and {} more", rest.len()),
        }
    }
}

pub(crate) async fn tick(ctx: &Ctx) -> Result<()> {
    let Cmd::Coordinator {
        cmd: Some(CoordinatorCmd::Tick { dry_run, baseline }),
        ..
    } = &ctx.cli.cmd
    else {
        unreachable!()
    };
    let dir = crate::fleet_config::machine_dir(&ctx.cli.instance)
        .context("no user config dir; set AGENT_FLEET_CONFIG_DIR")?;
    let Some(_lock) = tick::try_lock(&dir)? else {
        println!("coordinator tick: already running");
        return Ok(());
    };
    let cfg = crate::fleet_config::tick_config(&dir)?;
    let (state, replica) = ctx.snapshot_state().await?;
    if let Some(note) = &replica {
        eprintln!("agent-fleet: {note}");
    }
    let path = tick::snapshot_path(&dir);
    let mut first = false;
    let mut before = match tick::read_snapshot(&path) {
        Ok(snap) => {
            first = snap.is_none();
            snap.unwrap_or_default()
        }
        Err(e) => {
            // The snapshot is a cache. A corrupt one must not silence every later wake.
            eprintln!(
                "agent-fleet: tick: ignoring the snapshot at {}: {e:#}",
                path.display()
            );
            tick::Snapshot::default()
        }
    };
    let limits = match std::fs::read_to_string(dir.join("fleet.toml")) {
        Ok(src) => match crate::fleet_config::FleetConfig::parse(&src) {
            Ok(cfg) => cfg.limits(),
            Err(e) => {
                // The tick is the fleet's alarm path: a bad routing config must not keep
                // every other change from reaching the coordinator.
                eprintln!("agent-fleet: tick: fleet.toml limits unknown: {e:#}");
                crate::state::Limits::default()
            }
        },
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => crate::state::Limits::default(),
        Err(e) => return Err(e).context("read fleet.toml"),
    };
    let mut snap = tick::Snapshot::fleet_with_limits(&state, &limits, chrono::Utc::now());
    // #456: what each open PR looks like, for the log; only a changed one is written.
    let mut observed = (Vec::new(), Vec::new());
    // #848: the agents whose PR's checks ended while they wait.
    let mut rings = Vec::new();
    // #2012: the times of the open PRs' checks, and the heads they were read of.
    let mut timed = Vec::new();
    let mut unread = false;
    // #3173: the open PRs of each repository, whose running checks are looked at last.
    let mut lists: Vec<(String, Vec<crate::prs::OpenPr>)> = Vec::new();
    let mut lost_book = None;
    let mut main_runs = None;
    // #2233: for a first baseline, every PR on no live branch, sure or not.
    let mut unheld = tick::Snapshot::default();
    if cfg.prs {
        let gh = crate::forge::program();
        // CI is also read of what this machine's host serves by its `--repo` flag (#2012): the
        // coordinator hears of its red main and slow checks. Its PRs are nothing to wake for.
        let mine = crate::fleet_config::registered(&dir)?;
        let checkouts = crate::fleet_config::ci_repos(&ctx.paths.dir, &dir)?;
        let slugs: Vec<String> = checkouts.keys().cloned().collect();
        let watch = crate::fleet_config::watch_prs(&dir);
        let mut listed = tick::list_watched(&gh, &state, slugs, &watch).await;
        let others = listed.split_off(|slug| !mine.contains_key(slug));
        let results = &listed.results;
        // An agent whose branch is unknown might own a PR of its repository.
        let (live, unknown) = orphanpr::live_and_unknown(&state, |_| true);
        let host = ctx.host_name();
        for (slug, result) in results {
            match result {
                Ok(prs) => {
                    let unsure = orphanpr::may_hold(&unknown, &host, slug, |checkout| {
                        crate::fleet_config::slug_of(std::path::Path::new(checkout))
                    });
                    snap.add_listed(slug, prs, &before, &live, unsure);
                    unheld.add_listed(slug, prs, &tick::Snapshot::default(), &live, false);
                }
                Err(e) => {
                    // A network or gh blip is not fleet state. Keep the previous entries
                    // for this repository and mark it unavailable once, so cron's missing
                    // gh or an expired login cannot freeze every PR silently forever.
                    eprintln!("agent-fleet: tick: PRs for {slug} unknown: {e:#}");
                    snap.prs_unavailable(slug, &before);
                    unread = true;
                }
            }
        }
        observed = listed.observations(&state);
        // Of the others only the PRs that ended: a time is read of one merged between two ticks,
        // and the `pr.state` a time was written on does not stay open.
        observed.1.extend(others.observations(&state).1);
        for (slug, result) in &others.results {
            if let Err(e) = result {
                eprintln!("agent-fleet: tick: CI of {slug} unknown: {e:#}");
            }
        }
        let greens: Vec<_> = results
            .iter()
            .chain(&others.results)
            .filter_map(|(repo, prs)| Some((repo, prs.as_ref().ok()?)))
            .flat_map(|(repo, prs)| prs.iter().map(move |pr| ci_time::Green { repo, pr }))
            .collect();
        if !*dry_run && replica.is_none() {
            ci_time::attach(&gh, &dir, &checkouts, &state, &greens, &mut observed.0).await;
            timed = greens.iter().map(|g| g.pr.head.clone()).collect();
        }
        let spooled = tick::spooled_tells(&ctx.paths.spool());
        rings = tick::checks_rings(&state, results, &spooled);
        rings.extend(ci_time::rings(&state, chrono::Utc::now(), &spooled));
        // #3173: before the red ones are read, so that the lost job of a run that is over runs
        // again by then.
        if !*dry_run && !*baseline && replica.is_none() {
            let book = red_main::silent::again::Book::load(dir.join("ci-lost.json"));
            let mut book = book.map_err(|e| format!("what it did before is not known: {e:#}"));
            if let Ok(book) = &mut book {
                let read = results.iter().chain(&others.results);
                let read = read.filter_map(|(slug, prs)| Some((&**slug, &**prs.as_ref().ok()?)));
                let read: Vec<(&str, &[_])> = read.collect();
                // As it was before this goes on: the lists were read then.
                let all = read
                    .iter()
                    .flat_map(|(r, prs)| prs.iter().map(move |p| (*r, p)));
                let on = all.filter(|(r, p)| book.is_on(r, p));
                let on: Vec<String> = on.map(|(r, p)| format!("{r}#{}", p.number)).collect();
                rings.retain(|ring| !on.contains(&ring.reference));
                let went = red_main::silent::again::go_on(&gh, &state, &dir, book, &read).await;
                rings.extend(went);
            }
            lost_book = Some(book);
        }
        // #1433: a red default branch, asked for all repositories at once.
        let jobs_file = dir.join("ci-jobs.json");
        let jobs = red_main::Cache::load(&jobs_file);
        let ci_of = results.iter().chain(&others.results);
        let reds = futures_util::future::join_all(ci_of.map(|(slug, _)| {
            let (gh, dir, jobs) = (&gh, &dir, &jobs);
            async move {
                let read = async {
                    let machine = merge::machine_config(Some(dir), slug)?;
                    red_main::read_gated(gh, slug, &machine, jobs).await
                };
                (slug, read.await)
            }
        }))
        .await;
        if let Err(e) = jobs.save(&jobs_file) {
            eprintln!("agent-fleet: tick: CI jobs not kept: {e:#}");
        }
        main_runs = Some(jobs);
        for (slug, read) in reds {
            match read {
                Ok(Some((branch, mut ci))) => {
                    red_main::gone::dismiss(&state, slug, &mut ci);
                    for note in &ci.unread {
                        eprintln!("agent-fleet: tick: CI of {slug} {branch}: {note}");
                    }
                    rings.extend(red_main::rings(&state, slug, &branch, &ci.red, &spooled));
                    let lifted = red_main::lifted_rings;
                    rings.extend(lifted(&state, slug, &branch, &ci.lifted, &spooled));
                    let night = red_main::night::rings;
                    rings.extend(night(&state, slug, &branch, &ci.nights, &spooled));
                    let gone = red_main::gone::rings;
                    rings.extend(gone(&state, slug, &branch, &ci.gone, &spooled));
                    // It writes to GitHub, so not on a dry run or a replica.
                    if !*dry_run && replica.is_none() {
                        let act = red_main::lost::act;
                        rings.extend(act(&gh, &state, slug, &branch, &ci.lost, &spooled).await);
                    }
                    let now = chrono::Utc::now();
                    let on = format!("{slug}@{branch}");
                    let moved = red_main::mend::rings;
                    rings.extend(moved(&state, slug, &on, &ci.red, now, &spooled));
                    let dropped = &ci.dropped;
                    rings.extend(red_main::dropped_rings(
                        &state, slug, &branch, dropped, &spooled,
                    ));
                }
                // All green: what was told as mended is proved now.
                Ok(None) => {
                    let now = chrono::Utc::now();
                    for on in red_main::mend::told_on(&state, slug, &spooled) {
                        let moved = red_main::mend::rings;
                        rings.extend(moved(&state, slug, &on, &[], now, &spooled));
                    }
                }
                Err(e) => {
                    eprintln!("agent-fleet: tick: CI of {slug}'s default branch unknown: {e:#}");
                }
            }
        }
        if !*dry_run && !*baseline && replica.is_none() {
            // A list that could not be read has no PRs, and its default branch is still looked at.
            let all = listed.results.into_iter().chain(others.results);
            lists.extend(all.map(|(slug, prs)| (slug, prs.unwrap_or_default())));
        }
    }
    // #454: no `gh` needed; the host tells the implementer a veto or a gate refusal itself.
    let spooled = tick::spooled_tells(&ctx.paths.spool());
    rings.extend(tick::changes_rings(&state, &spooled));
    // #2830: no `gh` either for what a reviewer said too late to hold the merge.
    rings.extend(tick::ended_rings(&state, &spooled, chrono::Utc::now()));
    // Same gate as the pr.state writes: on the replica each tick would ring again.
    if *dry_run || replica.is_some() {
        rings.clear();
    }
    // Only against the hub: the replica lacks this host's spool, so every tick of an
    // outage would write the same observations again.
    let (observed, ended) = tick::pr_writes(*dry_run, replica.is_some(), observed);
    let probes: Vec<(String, String)> = cfg
        .probes
        .iter()
        .map(|(name, command)| (name.clone(), command.clone()))
        .collect();
    let results = futures_util::future::join_all(
        probes
            .into_iter()
            .map(|(name, command)| async move { (name, tick::run_probe(&command).await) }),
    )
    .await;
    for (name, result) in results {
        match result {
            Ok(Some(output)) => snap.add_probe(&name, output),
            Ok(None) => snap.probe_unavailable(&name, &before),
            Err(e) => {
                eprintln!("agent-fleet: tick: probe {name} unavailable: {e:#}");
                snap.probe_unavailable(&name, &before);
            }
        }
    }
    // #2233: a machine with no snapshot takes what is there as its baseline. Written now:
    // a quiet run writes none, and every later run would start over. Not while a repository
    // cannot be read: all its PRs would be news once it can.
    if first && !*dry_run && !*baseline {
        before = tick::scheduled::first_baseline(&mut snap, unheld);
        if !unread {
            tick::write_snapshot(&path, &before)?;
        }
    }
    // #456: only what outlived its dwell may wake — a divergence that settles inside it is
    // noise the coordinator never hears. The damped copy is what the diff, the wake and the
    // post-wake snapshot write see; `snap` stays the raw observation, which is what `--baseline`
    // must record (a damped baseline on a first install would be empty, and the whole inventory
    // would wake the coordinator one dwell later). The memory advances every tick, woken or
    // quiet, or no divergence could ever age into its dwell; a failed write is one tick's memory
    // lost, never the tick itself — above all on a full disk, the very run that must report it.
    let observed_path = tick::observed_path(&dir);
    let mut read_failed = false;
    let mut continuity = match tick::read_observed(&observed_path) {
        Ok(o) => o.unwrap_or_default(),
        Err(e) => {
            eprintln!(
                "agent-fleet: tick: ignoring the observations at {}: {e:#}",
                observed_path.display()
            );
            read_failed = true;
            tick::Continuity::default()
        }
    };
    let now_secs = chrono::Utc::now().timestamp().max(0) as u64;
    let mut reported = snap.clone();
    tick::damp(&mut reported, &before, &mut continuity, now_secs);
    let mut write_failed = false;
    if !*dry_run && let Err(e) = tick::write_observed(&observed_path, &continuity) {
        eprintln!("agent-fleet: tick: observations not written: {e:#}");
        write_failed = true;
    }
    reported = tick::reported_or_raw(reported, &snap, read_failed || write_failed);
    let out = TickOut {
        ctx,
        unwritten: Default::default(),
    };
    // The wake first: it never waits on the PR lookups and writes below.
    // #1469: told once for each shipped text, with the changes and like one.
    let stale = crate::shipped::untold(&dir);
    let said: Vec<String> = stale.iter().map(|s| s.line(&ctx.cli.instance)).collect();
    let woke = async {
        let mut changes = reported.diff(&before);
        let by = Actor {
            kind: ActorKind::Host,
            id: format!("host:{}", ctx.host_name()),
        };
        // #2233: a cron job on another machine reads the same fleet: what its tick told lately
        // is taken into this machine's baseline, not told again.
        if !*dry_run && !*baseline {
            let repos = crate::fleet_config::ci_repos(&ctx.paths.dir, &dir)?.len();
            let window = 2 * tick::scheduled::every(repos);
            let told;
            (changes, told) = tick::scheduled::told_elsewhere(
                &state,
                changes,
                &by.id,
                chrono::Utc::now(),
                window,
            );
            if !told.is_empty() {
                tick::write_snapshot(&path, &tick::scheduled::absorbed(&before, &told))?;
                // A wake writes the whole reported copy, which holds these too.
            }
        }
        if *dry_run {
            for line in &said {
                println!("{line}");
            }
            if changes.is_empty() && said.is_empty() {
                println!("coordinator tick: no change");
            } else {
                println!("{}", tick::render_changes(&changes));
            }
            return Ok(());
        }
        if *baseline {
            tick::write_snapshot(&path, &snap)?;
            println!(
                "coordinator tick: baseline written ({} entries)",
                snap.entries.len()
            );
            return Ok(());
        }
        if changes.is_empty() && said.is_empty() {
            println!("coordinator tick: no change");
            return Ok(());
        }
        let count = changes.len() + said.len();
        let pending = tick::has_pending_tick(&state);
        let plan = tick::TickPlan::plan(count, state.coordinator().is_some(), pending);
        if plan == tick::TickPlan::Wake {
            let body = Known::MsgSent(MsgSent {
                to: COORDINATOR.into(),
                kind: tick::TICK_KIND.into(),
                reference: tick::TICK_REF.into(),
                text: [tick::wake_prompt(&changes, &reported)]
                    .into_iter()
                    .chain(said.iter().cloned())
                    .collect::<Vec<_>>()
                    .join("\n\n"),
                closes: Vec::new(),
                group: None,
                answer_by: None,
            });
            let e = Envelope::new(by, &ctx.cli.project, body);
            out.write(tick::TICK_KIND, e).await?;
            if let Err(e) = crate::shipped::mark_told(&dir, &stale) {
                eprintln!("agent-fleet: tick: what was told is not kept: {e}");
            }
        }
        // The tell goes first: a snapshot write failure repeats a wake, while the opposite
        // order could lose one. Without a sent wake the snapshot is deliberately not written:
        // an unreported diff must stay a diff, not become the baseline.
        if plan.writes_snapshot() {
            // The reported copy, not the raw one: a divergence still too young to report was
            // no part of the wake, so it must not become the baseline — its clock runs on in
            // the continuity memory until it outlives its dwell or returns.
            tick::write_snapshot(&path, &reported)?;
        }
        match plan {
            tick::TickPlan::Wake => {
                println!("coordinator tick: woke the coordinator ({count} changes)")
            }
            tick::TickPlan::WithholdPending => {
                println!("coordinator tick: change withheld; a wake is already pending")
            }
            tick::TickPlan::WithholdNoCoordinator => {
                println!("coordinator tick: change withheld; no root coordinator is up")
            }
            tick::TickPlan::Quiet => unreachable!(),
        }
        Ok::<(), anyhow::Error>(())
    }
    .await;
    let gh = crate::forge::program();
    let mut observed = observed;
    let ended = tick::ended_observations(&gh, &ended).await;
    let greens: Vec<_> = ended
        .iter()
        .filter(|e| !timed.contains(&e.pr.head))
        .map(|e| ci_time::Green {
            repo: &e.state.repo,
            pr: &e.pr,
        })
        .collect();
    let mut ends: Vec<_> = ended.iter().map(|e| e.state.clone()).collect();
    // Only what was asked of the hub's state is ended, so this is no dry run and no replica.
    let checkouts = crate::fleet_config::ci_repos(&ctx.paths.dir, &dir).unwrap_or_default();
    ci_time::attach(&gh, &dir, &checkouts, &state, &greens, &mut ends).await;
    observed.extend(ends);
    let host = Actor {
        kind: ActorKind::Host,
        id: format!("host:{}", ctx.host_name()),
    };
    for o in observed {
        let what = format!("pr.state of {}#{}", o.repo, o.pr);
        let body = Known::PrState(o);
        // An unwritten observation is written by the next tick.
        let e = Envelope::new(host.clone(), &ctx.cli.project, body);
        if let Err(e) = out.write(&what, e).await {
            eprintln!("agent-fleet: tick: {what} not written: {e:#}");
        }
    }
    write_rings(&out, &host, rings).await;
    // #1563: the marks of CI time. One that was not written is owed again by the next tick.
    if !*dry_run && replica.is_none() {
        let (owed, mut book) =
            crate::ci_mark::look(&gh, &dir, &checkouts, &state, chrono::Utc::now()).await;
        for owed in owed {
            let what = format!("INFO {} to {}", owed.ring.reference, owed.ring.to);
            println!("coordinator tick: {what}");
            let body = Known::MsgSent(owed.ring.clone());
            let e = Envelope::new(host.clone(), &ctx.cli.project, body);
            match out.write(&what, e).await {
                Ok(()) => book.said(&owed),
                Err(e) => eprintln!("agent-fleet: tick: {what} not written: {e:#}"),
            }
        }
        book.save(&dir);
    }
    // A tick that failed above does not count; a quiet one does.
    let completed = tick::completed_path(&dir);
    let before = tick::read_completed(&completed).ok().flatten();
    let counts = woke.is_ok() && out.all_written().is_ok() && !*dry_run;
    if counts && let Err(e) = tick::write_completed(&completed, chrono::Utc::now()) {
        eprintln!("agent-fleet: tick: completion not recorded: {e:#}");
    }
    // #3173: last, as it may wait a minute for its second look: nothing else waits with it.
    if let Some(book) = lost_book.filter(|_| !lists.is_empty()) {
        let mut book = book;
        let book = book.as_mut().map_err(|why| why.as_str());
        running_jobs(&out, &host, &gh, &dir, &state, &lists, book, main_runs).await;
    }
    let written = out.all_written();
    if counts && written.is_err() {
        // What was refused last takes the completion back.
        let back = match before {
            Some(at) => tick::write_completed(&completed, at),
            None => std::fs::remove_file(&completed).map_err(Into::into),
        };
        if let Err(e) = back {
            eprintln!("agent-fleet: tick: completion not taken back: {e:#}");
        }
    }
    woke.and(written)
}

/// #3173: the running jobs of the open PRs and default branches: whose machine is gone, which are
/// slow, and what waits long for a machine. `main_runs` has the runs the red reads listed.
#[allow(clippy::too_many_arguments)]
async fn running_jobs(
    out: &TickOut<'_>,
    host: &Actor,
    gh: &str,
    dir: &std::path::Path,
    state: &State,
    lists: &[(String, Vec<crate::prs::OpenPr>)],
    book: Result<&mut red_main::silent::again::Book, &str>,
    main_runs: Option<red_main::Cache>,
) {
    let file = dir.join("ci-files.json");
    let cache = red_main::Cache::load(&file);
    let repos: Vec<_> = lists
        .iter()
        .map(|(r, prs)| (r.as_str(), &prs[..]))
        .collect();
    let seen = red_main::silent::look(gh, &repos, &cache, red_main::silent::APART).await;
    if let Some(mut seen) = seen {
        let lost = std::mem::take(&mut seen.lost);
        let lost = red_main::silent::again::act(gh, state, dir, book, lost).await;
        let spooled = tick::spooled_tells(&out.ctx.paths.spool());
        let rings = red_main::silent::rings(state, &lost, &spooled);
        write_rings(out, host, rings).await;
        let main_runs = main_runs.unwrap_or_default();
        let asks = (gh, &cache, &main_runs);
        let who = |repo: &str| ci_time::lead(state, repo, chrono::Utc::now());
        let rings = red_main::usual::rings(asks, state, dir, &seen, &spooled, &who).await;
        write_rings(out, host, rings).await;
    }
    if let Err(e) = cache.save(&file) {
        eprintln!("agent-fleet: tick: workflow files not kept: {e:#}");
    }
}

async fn write_rings(out: &TickOut<'_>, host: &Actor, rings: Vec<MsgSent>) {
    for ring in rings {
        let what = format!("{} {} to {}", ring.kind, ring.reference, ring.to);
        println!("coordinator tick: {what}");
        // The write prints whether it was sent or spooled; a spooled ring is not built
        // again while it waits, and an unwritten one is owed again by the next tick.
        let body = Known::MsgSent(ring);
        let e = Envelope::new(host.clone(), &out.ctx.cli.project, body);
        if let Err(e) = out.write(&what, e).await {
            eprintln!("agent-fleet: tick: {what} not written: {e:#}");
        }
    }
}

pub(crate) async fn rotate(ctx: &Ctx, now: DateTime<Utc>) -> Result<()> {
    let Cmd::Coordinator {
        cmd: Some(CoordinatorCmd::Rotate { finish }),
        ..
    } = &ctx.cli.cmd
    else {
        unreachable!()
    };
    // First: a chat has no pane, and its person runs this in no pane either.
    if finish.is_none() {
        refuse_while_moved(&ctx.paths.dir)?;
    }
    let dir = crate::fleet_config::machine_dir(&ctx.cli.instance)
        .context("no user config dir; set AGENT_FLEET_CONFIG_DIR")?;
    let (Ok(pane), Some(sock)) = (
        std::env::var("HERDR_PANE_ID"),
        std::env::var_os("HERDR_SOCKET_PATH").map(mux::Mux::herdr),
    ) else {
        bail!(
            "run rotate in the coordinator's herdr pane: HERDR_PANE_ID and HERDR_SOCKET_PATH are unset"
        );
    };
    let log_path = dir.join("coordinator-rotate.log");
    let me = ctx.me().await?;
    if let Some(pane) = finish {
        eprintln!("{now}: rotating {} in {pane}", me.id);
        let RotationStart {
            state,
            session,
            handover,
            attempt,
        } = rotation_start_or_report(ctx, &me, &dir, pane, &sock).await?;
        let started = Known::RotateStarted(event::RotateStarted {
            agent: me.id.clone(),
            session: session.clone(),
            attempt,
        });
        if let Err(e) = ctx
            .write(Envelope::new(me.clone(), &ctx.cli.project, started))
            .await
        {
            eprintln!("agent-fleet: rotate: write rotate.started: {e:#}");
        }

        // #458: on the record, for `doctor` and the host's next nudge; told to `to`.
        // A stall is a step of Rotating, not a failure: only `over` writes rotate.failed.
        let report = async |reason: String, to: Vec<String>, over: bool, at_shell: bool| {
            eprintln!("agent-fleet: rotate: {reason}");
            if over {
                let failed = Known::RotateFailed(event::RotateFailed {
                    agent: me.id.clone(),
                    reason: reason.clone(),
                    session: Some(session.clone()),
                    attempt: Some(attempt),
                    at_shell: Some(at_shell),
                });
                if let Err(w) = ctx
                    .write(Envelope::new(me.clone(), &ctx.cli.project, failed))
                    .await
                {
                    eprintln!("agent-fleet: rotate: write rotate.failed: {w:#}");
                }
            }
            let text = match over {
                true => format!(
                    "coordinator rotate failed: {reason}. {}The handover is back at {}; log: {}",
                    match at_shell {
                        true => format!("{}. ", rotate::LOOKS_AGAIN),
                        false => String::new(),
                    },
                    rotate::handover_path(&dir).display(),
                    log_path.display()
                ),
                false => format!(
                    "coordinator rotate stalled: {reason}. Look at the pane; log: {}",
                    log_path.display()
                ),
            };
            for to in to {
                let body = Known::MsgSent(MsgSent {
                    to: to.clone(),
                    kind: "BLOCKED".into(),
                    reference: "coordinator-rotate".into(),
                    text: text.clone(),
                    closes: Vec::new(),
                    group: None,
                    answer_by: None,
                });
                if let Err(w) = ctx
                    .write(Envelope::new(me.clone(), &ctx.cli.project, body))
                    .await
                {
                    eprintln!("agent-fleet: rotate: tell {to}: {w:#}");
                }
            }
        };

        let backup = rotate::rotating_path(&dir);
        if let Err(e) = std::fs::rename(rotate::handover_path(&dir), &backup) {
            let reason = format!("move the handover aside for the rotation: {e}");
            if let Err(w) =
                rotate::fail_rotation(&dir, attempt, &session, reason.clone(), false).await
            {
                eprintln!(
                    "agent-fleet: rotate: record the failure: {w:#}; no rotate.failed is reported"
                );
                return Err(anyhow::Error::msg(reason));
            }
            report(reason.clone(), vec![COORDINATOR.to_string()], true, false).await;
            return Err(anyhow::Error::msg(reason));
        }
        // The fresh session starts where the pane's shell stands, unless a folder is configured.
        let stood = rotate::pane_shell(&sock, pane).await.ok().map(|(at, _)| at);
        let prepared = rotate::prepare(&dir, &me.id, pane, &handover, stood.as_deref()).await;
        let (name, argv, folder) = match prepared {
            Ok(p) => (p.name, p.argv, p.folder.map(|f| (f, p.prompt))),
            Err(e) => {
                let reason = format!("{e:#}");
                if let Err(w) =
                    rotate::fail_rotation(&dir, attempt, &session, reason.clone(), false).await
                {
                    eprintln!(
                        "agent-fleet: rotate: record the failure: {w:#}; no rotate.failed is reported"
                    );
                    return Err(e);
                }
                report(reason.clone(), vec![COORDINATOR.to_string()], true, false).await;
                return Err(e);
            }
        };

        // The nudge is this session's: acked once the rotation state owns the attempt,
        // never typed into the next one, and its snapshot never nudges that one (#414).
        rotate::retire_session(&ctx.paths.dir, &me.id);
        for ack in rotate_acks(&state, &me, &ctx.cli.project, Utc::now()) {
            if let Err(e) = ctx.write(ack).await {
                eprintln!("agent-fleet: rotate: ack the ROTATE nudge: {e:#}");
            }
        }

        crate::typed::note_openings(&ctx.paths.dir, &argv);
        let (late_tx, mut late_rx) = tokio::sync::mpsc::unbounded_channel::<String>();
        let (step_tx, mut step_rx) = tokio::sync::mpsc::unbounded_channel::<rotate::StepWrite>();
        let step_dir = dir.clone();
        let step_session = session.clone();
        let step_writer = tokio::spawn(async move {
            while let Some((step, ack)) = step_rx.recv().await {
                let written = match step {
                    rotate::Step::OldGone => {
                        rotate::record_old_gone(&step_dir, attempt, &step_session).await
                    }
                    _ => {
                        let event = rotate::RotationEvent::Step {
                            attempt,
                            session: step_session.clone(),
                            step,
                        };
                        rotate::update_rotation(&step_dir, &event).await.map(|_| ())
                    }
                };
                if let Some(ack) = ack {
                    let _ = ack.send(written.map_err(|e| format!("{e:#}")));
                } else if let Err(e) = written {
                    eprintln!("agent-fleet: rotate: write rotation step: {e:#}");
                }
            }
        });
        let (old_tx, mut old_rx) = tokio::sync::mpsc::unbounded_channel();
        let (old_dir, old_session) = (dir.clone(), session.clone());
        let old_writer = tokio::spawn(async move {
            while let Some(held) = old_rx.recv().await {
                let old = rotate::RotationEvent::Old {
                    attempt,
                    session: old_session.clone(),
                    held,
                };
                if let Err(e) = rotate::update_rotation(&old_dir, &old).await {
                    eprintln!("agent-fleet: rotate: write down the old session: {e:#}");
                }
            }
        });
        // What a doorbell left unsent in the old session's box may name; unread: none is ours.
        let tells: std::collections::BTreeSet<String> = ctx
            .state()
            .await
            .map(|s| s.mail.into_keys().collect())
            .unwrap_or_default();
        // Where the fresh session starts, for its start record.
        let at = match &folder {
            Some((path, _)) => path.clone(),
            None => stood.unwrap_or_else(|| std::env::current_dir().unwrap_or_default()),
        };
        let start_args = argv.clone();
        let data = ctx.paths.dir.clone();
        let swap = async move {
            let done = rotate::finish_watched(
                &sock,
                pane,
                &name,
                &argv,
                &backup,
                &rotate::WAITS,
                rotate::FinishWatch {
                    late: Some(&late_tx),
                    steps: Some(&step_tx),
                    tells: Some(&tells),
                    data: Some(&data),
                    old: Some(&old_tx),
                    folder: folder
                        .as_ref()
                        .map(|(path, prompt)| rotate::Folder { path, prompt }),
                },
            )
            .await;
            drop(step_tx);
            drop(late_tx);
            drop(old_tx);
            if let Err(e) = old_writer.await {
                eprintln!("agent-fleet: rotate: writer of the old session: {e:#}");
            }
            if let Err(e) = step_writer.await {
                eprintln!("agent-fleet: rotate: rotation step writer: {e:#}");
            }
            done.map(|elsewhere| (name, elsewhere))
        };
        let stalls = async {
            while let Some(why) = late_rx.recv().await {
                let leads = match ctx.state().await {
                    Ok(s) => rotate::standing_leads(&s),
                    Err(_) => vec![COORDINATOR.to_string()],
                };
                report(why, leads, false, false).await;
            }
        };
        let (done, ()) = tokio::join!(swap, stalls);
        let e = match done {
            Ok((name, elsewhere)) => {
                // Past herdr's `agent start … --`.
                let skip = start_args
                    .iter()
                    .position(|a| a == "--")
                    .map_or(0, |i| i + 1);
                // The program is the one that was started: `--kind` of that command.
                let mut words = start_args.iter().skip_while(|a| *a != "--kind");
                if let Some(kind) = words.nth(1) {
                    starts::coordinator(&ctx.paths.dir, &me.id, kind, &start_args[skip..], &at);
                }
                if let Some(said) = elsewhere {
                    eprintln!("agent-fleet: rotate: {said}");
                    let body = Known::MsgSent(MsgSent {
                        to: COORDINATOR.into(),
                        kind: "BLOCKED".into(),
                        reference: "coordinator-rotate".into(),
                        text: said,
                        closes: Vec::new(),
                        group: None,
                        answer_by: None,
                    });
                    if let Err(w) = ctx
                        .write(Envelope::new(me.clone(), &ctx.cli.project, body))
                        .await
                    {
                        eprintln!("agent-fleet: rotate: tell the folder: {w:#}");
                    }
                }
                // The file must know the swap succeeded before this process exits:
                // the host fails a Rotating whose finish child is gone. A refusal is
                // final; an I/O error is retried for a few seconds. Success is never
                // printed while the authority did not record it.
                let mut recorded = false;
                let mut record_error = None;
                for try_ in 0..5 {
                    match rotate::finish_rotation(&dir, attempt, &session).await {
                        Ok(_) => {
                            recorded = true;
                            break;
                        }
                        Err(e) if e.downcast_ref::<rotate::RotationRefused>().is_some() => {
                            eprintln!("agent-fleet: rotate: record the finished rotation: {e:#}");
                            record_error = Some(e);
                            break;
                        }
                        Err(e) => {
                            eprintln!("agent-fleet: rotate: record the finished rotation: {e:#}");
                            record_error = Some(e);
                            if try_ < 4 {
                                tokio::time::sleep(std::time::Duration::from_secs(1)).await;
                            }
                        }
                    }
                }
                if !recorded {
                    let e = record_error
                        .unwrap_or_else(|| anyhow::Error::msg("unknown rotation write error"));
                    return Err(e.context(
                        "the rotation finished, but the rotation state did not record it",
                    ));
                }
                println!(
                    "{}: rotated: a fresh session of {name} started in {pane}",
                    Utc::now()
                );
                return Ok(());
            }
            Err(e) => e,
        };
        // The pane at its shell has no coordinator to read a tell now: the standing
        // leads hear of it, and the coordinator copy waits for the next role holder.
        // Otherwise the old session still holds the role.
        let at_shell = e.downcast_ref::<rotate::AtShell>().is_some();
        let reason = format!("{e:#}");
        if let Err(w) =
            rotate::fail_rotation(&dir, attempt, &session, reason.clone(), at_shell).await
        {
            eprintln!(
                "agent-fleet: rotate: record the failure: {w:#}; no rotate.failed is reported"
            );
            // The host recorded the attempt done from a new session in the pane, yet this
            // process saw its own start fail. That session is most likely the
            // replacement, so no failure is declared; the coordinator role's holder
            // gets a note to check the pane, never the standing leads.
            if matches!(
                rotate::read_rotation(&dir).await,
                Ok(rotate::Rotation::Done { attempt: done, .. }) if done == attempt
            ) {
                report(
                    format!(
                        "its own start failed ({reason}), though the rotation was recorded done; check that {pane} holds the coordinator"
                    ),
                    vec![COORDINATOR.to_string()],
                    false,
                    false,
                )
                .await;
            }
            return Err(e);
        }
        // The failure is recorded: a failed state read still reports it.
        let to = ctx
            .state()
            .await
            .map(|s| rotate::failure_recipients(&s, at_shell))
            .unwrap_or_else(|_| vec![COORDINATOR.to_string()]);
        report(reason, to, true, at_shell).await;
        return Err(e);
    }
    refuse_while_moved(&ctx.paths.dir)?;
    let state = ctx.state().await?;
    rotate::refuse_unless_coordinator(&state, &me.id)?;
    rotate::name_of(&me.id, &pane)?;
    let mut current = rotate::read_rotation(&dir).await?;
    if let rotate::Rotation::Rotating {
        pid,
        pid_started,
        started,
        ..
    } = &current
    {
        if rotate::rotation_holder_alive(*pid, *pid_started, *started) {
            bail!(
                "rotation attempt {} is already in flight; progress in {}",
                current.last_attempt(),
                log_path.display()
            );
        }
        if let Some(current_session) = state.session_of(&me.id)
            && rotate::is_replacement_incarnation(&current, &current_session)
        {
            complete_replacement_incarnation(&dir, &current_session).await?;
        } else if complete_pane_incarnation(&dir, &sock, &current).await? {
        } else {
            let reportable = matches!(
                &current,
                rotate::Rotation::Rotating { agent, .. } if agent.is_empty() || agent == &me.id
            );
            let at_shell = rotate::pane_at_shell(&sock, &pane).await;
            if reportable
                && let Some(recovered) = rotate::recover_dead_rotation(&dir, at_shell).await?
            {
                report_recovered_rotation(ctx, &me, &state, &recovered).await;
            }
        }
        current = rotate::read_rotation(&dir).await?;
    }
    let session = state.session_of(&me.id).unwrap_or_default();
    if let Err(e) = refuse_unstartable(&current, &me.id, &session) {
        bail!("{e:#}; progress in {}", log_path.display());
    }
    rotate::read_handover(&dir, std::time::SystemTime::now())?;
    // A bad fleet.toml refuses here, before the old session is told to end its turn.
    crate::fleet_config::coordinator_model(&dir)?;
    if let Some(folder) = rotate::coordinator_folder(&dir)? {
        rotate::folder_reachable(&sock, &pane, &folder, setup::ROTATES_TO).await?;
    }
    let log = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&log_path)
        .with_context(|| format!("open {}", log_path.display()))?;
    // Its own process group: the old session's exit must not take the swap with it.
    use std::os::unix::process::CommandExt;
    let child = std::process::Command::new(crate::cmdline::this_exe()?)
        .args(["--instance", &ctx.cli.instance, "coordinator", "rotate"])
        .args(["--finish", &pane])
        .stdin(std::process::Stdio::null())
        .stdout(log.try_clone()?)
        .stderr(log)
        .process_group(0)
        .spawn();
    if let Err(e) = child {
        return Err(anyhow::Error::new(e).context("start the rotation"));
    }
    println!(
        "rotating {}: end this turn now. Once you are idle you get /exit and a fresh session starts in {pane} with the handover; progress in {}, a failure comes back as a tell",
        me.id,
        log_path.display()
    );
    Ok(())
}

/// What a program that takes this process's place gets of `vars`. One that is no text cannot be
/// put into the question as it is, so nothing is asked and nothing starts.
fn own_variables(
    vars: &[&str],
    var: impl Fn(&str) -> Option<std::ffi::OsString>,
) -> Result<crate::program::start::Told> {
    let has = |v: &&str| {
        let value = var(v).map(std::ffi::OsString::into_string).transpose();
        let value = value.map_err(|_| anyhow::anyhow!("{v} is not valid UTF-8: not started"))?;
        Ok((v.to_string(), value))
    };
    vars.iter().map(has).collect()
}

/// The program's own arguments in `argv`: past its name, or herdr's `agent start … --`.
fn own_args(argv: &[String], in_pane: bool) -> &[String] {
    let skip = match in_pane {
        true => argv.iter().position(|a| a == "--").map_or(1, |i| i + 1),
        false => 1,
    };
    &argv[skip..]
}

fn before_prompt(own: &[String]) -> &[String] {
    own.split(|a| a == "--").next().unwrap_or_default()
}

/// What the record of a start by hand keeps of its arguments.
fn recorded(how: Coordinator, own: &[String]) -> &[String] {
    match how {
        Coordinator::PromptFile => own,
        // Its arguments are the prompt itself: built from the config again.
        Coordinator::Args(_) => &[],
        Coordinator::ByPath(_) => before_prompt(own),
    }
}

#[cfg(test)]
mod tests {
    /// #2227: a coordinator in a chat is not rotated, and the words say how to a fresh chat.
    #[test]
    fn a_seated_chat_is_not_rotated_and_the_two_moves_are_named() {
        let dir = tempfile::tempdir().unwrap();
        super::refuse_while_moved(dir.path()).unwrap();
        std::fs::write(
            crate::seat::path(dir.path()),
            r#"{"version":1,"attempt":"a","state":"seated","session":"s","program":"claude",
                "url":"http://127.0.0.1:1","token_file":"/none","thread":"mcp:chat"}"#,
        )
        .unwrap();
        let said = super::refuse_while_moved(dir.path())
            .unwrap_err()
            .to_string();
        for command in ["move --to herdr", "move --to t3code"] {
            assert!(said.contains(command), "{said}");
        }
    }

    use super::*;

    #[test]
    fn a_variable_that_is_no_text_starts_nothing() {
        use std::os::unix::ffi::OsStringExt;
        let odd = |v: &str| (v == "CODEX_HOME").then(|| std::ffi::OsString::from_vec(vec![0xff]));
        let why = own_variables(&["HOME", "CODEX_HOME"], odd).unwrap_err();
        assert!(why.to_string().contains("CODEX_HOME is not valid"), "{why}");
        let none = own_variables(&["HOME", "CODEX_HOME"], |v| {
            (v == "HOME").then(|| "".into())
        });
        let none = none.unwrap();
        assert_eq!(
            (none["HOME"].as_deref(), &none["CODEX_HOME"]),
            (Some(""), &None)
        );
    }

    /// Claude's record is what it was before there was a general start: all but the program.
    #[test]
    fn a_start_by_hand_is_recorded_with_what_a_restart_needs() {
        let d = tempfile::tempdir().unwrap();
        for pane in [None, Some(("p1", COORDINATOR))] {
            let start = |kind: &str| {
                let argv = setup::coordinator_argv(kind, d.path(), "P".into(), pane, d.path());
                let how = crate::program::Program::of(kind).unwrap().start.coordinator;
                let argv = argv.unwrap();
                let own = own_args(&argv, pane.is_some());
                (own.to_vec(), recorded(how, own).to_vec())
            };
            let (own, kept) = start("claude");
            assert_eq!(own[..2], ["--name", COORDINATOR]);
            assert_eq!(kept, own);
            if pane.is_none() {
                assert!(start("omp").1.is_empty());
                let (own, kept) = start("codex");
                assert_eq!(kept, crate::program::codex_guard_args());
                assert_eq!(kept[..], own[..own.len() - 2]);
            }
        }
    }

    #[tokio::test]
    async fn doctor_names_a_coordinator_resumed_without_its_folder_and_lean_start() {
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
        let dir = tempfile::tempdir().unwrap();
        let (cfg, home) = (dir.path().join("cfg"), dir.path().join("home"));
        std::fs::create_dir_all(cfg.join("lean")).unwrap();
        std::fs::create_dir(&home).unwrap();
        let toml = format!("[coordinator]\ncwd = {:?}\n", home.display().to_string());
        std::fs::write(cfg.join("fleet.toml"), toml).unwrap();
        let lean = cfg.join("lean/fleet-settings.json").display().to_string();
        let sock = dir.path().join("herdr.sock");
        let listener = tokio::net::UnixListener::bind(&sock).unwrap();
        // The pane's program is what `now` says: its argv and folder.
        let now = std::sync::Arc::new(std::sync::Mutex::new(serde_json::Value::Null));
        let shown = now.clone();
        let fake = tokio::spawn(async move {
            loop {
                let (stream, _) = listener.accept().await.unwrap();
                let (rd, mut wr) = stream.into_split();
                let line = BufReader::new(rd).lines().next_line().await.unwrap();
                let body = if line.unwrap().contains("agent.get") {
                    serde_json::json!({ "result": { "agent": { "name": "root" } } })
                } else {
                    let proc = shown.lock().unwrap().clone();
                    serde_json::json!({ "result": { "process_info": {
                        "foreground_process_group_id": 7, "foreground_processes": [proc] } } })
                };
                wr.write_all(format!("{body}\n").as_bytes()).await.unwrap();
            }
        });
        let root = "agent:h/s/root";
        let mut s = State::default();
        let up = event::AgentUp {
            agent: root.into(),
            host: "h".into(),
            pane: Some("w:1".into()),
            kind: Some("claude".into()),
            state: AgentState::Idle,
        };
        let role = event::AgentRole {
            agent: root.into(),
            level: Some(Level::RootCoordinator),
            domain: None,
            lead: None,
        };
        for known in [Known::AgentUp(up), Known::AgentRole(role)] {
            let actor = Actor {
                kind: ActorKind::Host,
                id: "host:h".into(),
            };
            s.apply(&Envelope::new(actor, "p", known).into_event());
        }
        let sock = mux::Mux::herdr(&sock);
        let run = |argv: &[&str], cwd: &std::path::Path| {
            *now.lock().unwrap() =
                serde_json::json!({ "pid": 7, "argv": argv, "cwd": cwd.display().to_string() });
            start_finding(&s, "h", "default", &cfg, &sock)
        };
        let good = ["claude", "--settings", lean.as_str(), "--", "go"];
        assert!(run(&good, &home).await.is_none());
        let found = run(&["claude", "--resume", "x"], dir.path()).await.unwrap();
        for says in [
            "not in [coordinator] cwd",
            "lean start",
            "coordinator rotate",
        ] {
            assert!(found.detail.contains(says), "{}", found.detail);
        }
        fake.abort();
    }

    /// A hub, a live up root coordinator and its CLI context for rotation tests.
    async fn rotation_rig(
        dir: &tempfile::TempDir,
    ) -> (Ctx, Actor, Client, tokio::task::JoinHandle<()>, String) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let app = hub::router(
            hub::Hub::new(Store::open(&dir.path().join("hub.db")).unwrap()).unwrap(),
            "tok".into(),
        );
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let token = dir.path().join("token");
        std::fs::write(&token, "tok").unwrap();
        let data = dir.path().join("data");
        std::fs::create_dir_all(&data).unwrap();
        let seed = Client::new(&base, "tok".into(), data.join("spool"));
        let c = "agent:h/s/coordinator";
        let up = Envelope::new(
            Actor {
                kind: ActorKind::Host,
                id: "host:h".into(),
            },
            "p",
            Known::AgentUp(AgentUp {
                agent: c.into(),
                host: "h".into(),
                kind: Some("claude".into()),
                state: AgentState::Idle,
                pane: Some("w:1".into()),
            }),
        );
        let session = up.id.clone();
        seed.write(&up).await.unwrap();
        seed.write(&Envelope::new(
            Actor {
                kind: ActorKind::Agent,
                id: c.into(),
            },
            "p",
            Known::AgentRole(AgentRole {
                agent: c.into(),
                level: Some(Level::RootCoordinator),
                lead: None,
                domain: None,
            }),
        ))
        .await
        .unwrap();
        let cli = Cli::try_parse_from([
            "agent-fleet",
            "--hub",
            &base,
            "--token-file",
            token.to_str().unwrap(),
            "--as",
            c,
            "--project",
            "p",
            "coordinator",
            "rotate",
        ])
        .unwrap();
        let ctx = Ctx {
            cli,
            paths: Paths { dir: data },
        };
        let me = Actor {
            kind: ActorKind::Agent,
            id: c.into(),
        };
        (ctx, me, seed, server, session)
    }

    #[tokio::test]
    async fn a_rotation_without_the_guard_prepares_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let away = crate::tmpdir::base().unwrap().join("no-guard");
        std::fs::create_dir_all(&away).unwrap();
        let prepare = async || rotate::prepare(dir.path(), "agent:h/s/c", "w:1", "h", None).await;
        let Err(e) = prepare().await else {
            panic!("refused");
        };
        assert!(format!("{e:#}").contains("claude is not started"), "{e:#}");
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
        std::fs::remove_dir(&away).unwrap();
        prepare().await.unwrap();
    }

    #[tokio::test]
    async fn a_coordinator_that_is_moved_is_not_rotated() {
        let dir = tempfile::tempdir().unwrap();
        let (ctx, me, _seed, _server, _) = rotation_rig(&dir).await;
        let cfg = dir.path().join("cfg");
        std::fs::create_dir_all(&cfg).unwrap();
        std::fs::write(rotate::handover_path(&cfg), "handover").unwrap();
        std::fs::create_dir_all(&ctx.paths.dir).unwrap();
        let seat = crate::seat::Seat::begin(crate::seat::Place {
            session: "s".into(),
            program: "claude".into(),
            url: "http://127.0.0.1:1".into(),
            token_file: "t".into(),
        });
        crate::seat::write(&ctx.paths.dir, &seat).unwrap();
        let refused = rotation_start(&ctx, &me, &cfg, "w:1", &mux::Mux::herdr("/missing")).await;
        let Err(e) = refused else {
            panic!("refused");
        };
        let said = format!("{e:#}");
        assert!(said.contains("being moved"), "{said}");
        let now = rotate::read_rotation(&cfg).await.unwrap();
        assert_eq!(now.last_attempt(), 0, "no rotation was recorded");
    }

    /// A rotation reader that recovers a dead finish child puts that failure on the fleet
    /// record itself. Otherwise a retry before the host's next minute would make the failure
    /// vanish into the local file.
    #[tokio::test]
    async fn a_recovered_dead_rotation_is_reported_by_the_reader() {
        let dir = tempfile::tempdir().unwrap();
        let (ctx, me, seed, server, session) = rotation_rig(&dir).await;
        let cfg = dir.path().join("cfg");
        std::fs::create_dir_all(&cfg).unwrap();
        std::fs::write(rotate::handover_path(&cfg), "handover").unwrap();
        rotate::update_rotation(
            &cfg,
            &rotate::RotationEvent::Start {
                session: session.clone(),
                attempt: 1,
                agent: me.id.clone(),
                pid: 999_999,
                pid_started: Some(DateTime::from_timestamp(1_700_000_000, 0).unwrap()),
                started: Utc::now(),
                handover: "handover".into(),
                pane: "w:1".into(),
            },
        )
        .await
        .unwrap();
        let started = rotation_start(&ctx, &me, &cfg, "w:1", &mux::Mux::herdr("/missing"))
            .await
            .unwrap();
        assert_eq!(started.attempt, 2, "the retry starts after the recovery");
        let s = seed.state().await.unwrap();
        assert!(
            matches!(
                s.rotations.get(&me.id),
                Some(crate::state::Rotation::Failed { attempt: 1, .. })
            ),
            "the recovered failure folded: {:?}",
            s.rotations
        );
        assert!(
            s.mail.values().map(|m| &m.msg).any(|m| {
                m.to == COORDINATOR
                    && m.kind == "BLOCKED"
                    && m.reference == "coordinator-rotate"
                    && m.text.contains("attempt 1")
                    && m.text.contains("finish process")
            }),
            "the recovery is told: {:?}",
            s.mail.values().map(|m| &m.msg).collect::<Vec<_>>()
        );
        server.abort();
    }

    /// A rotation another agent id owns is not consumed by the coordinator that inherited the
    /// role: only that agent or its host may write the failure, so the dead child waits for the
    /// host rather than vanishing into the local file.
    #[tokio::test]
    async fn a_foreign_dead_rotation_is_left_for_its_host_to_report() {
        let dir = tempfile::tempdir().unwrap();
        let (ctx, me, seed, server, session) = rotation_rig(&dir).await;
        let cfg = dir.path().join("cfg");
        std::fs::create_dir_all(&cfg).unwrap();
        std::fs::write(rotate::handover_path(&cfg), "handover").unwrap();
        rotate::update_rotation(
            &cfg,
            &rotate::RotationEvent::Start {
                session: session.clone(),
                attempt: 1,
                agent: "agent:h/s/old-coordinator".into(),
                pid: 999_999,
                pid_started: Some(DateTime::from_timestamp(1_700_000_000, 0).unwrap()),
                started: Utc::now(),
                handover: "handover".into(),
                pane: "w:1".into(),
            },
        )
        .await
        .unwrap();
        let err = rotation_start(&ctx, &me, &cfg, "w:1", &mux::Mux::herdr("/missing"))
            .await
            .unwrap_err();
        assert!(
            err.to_string().contains("host"),
            "the refusal names the owner that may report it: {err:#}"
        );
        assert!(
            matches!(
                rotate::read_rotation(&cfg).await.unwrap(),
                rotate::Rotation::Rotating { attempt: 1, .. }
            ),
            "the foreign recovery is left for the host"
        );
        let s = seed.state().await.unwrap();
        assert!(
            s.mail
                .values()
                .map(|m| &m.msg)
                .all(|m| m.reference != "coordinator-rotate"),
            "no half-reported failure: {:?}",
            s.mail.values().map(|m| &m.msg).collect::<Vec<_>>()
        );
        server.abort();
    }

    /// A rotation file from before `Rotating` carried its agent id is ambiguous. The current
    /// coordinator that recovers it is the same fallback the host uses, so the fleet record is
    /// not lost merely because the old file cannot name its writer.
    #[tokio::test]
    async fn a_legacy_dead_rotation_is_reported_as_the_current_coordinator() {
        let dir = tempfile::tempdir().unwrap();
        let (ctx, me, seed, server, session) = rotation_rig(&dir).await;
        let cfg = dir.path().join("cfg");
        std::fs::create_dir_all(&cfg).unwrap();
        std::fs::write(rotate::handover_path(&cfg), "handover").unwrap();
        rotate::update_rotation(
            &cfg,
            &rotate::RotationEvent::Start {
                session: session.clone(),
                attempt: 1,
                agent: String::new(),
                pid: 999_999,
                pid_started: Some(DateTime::from_timestamp(1_700_000_000, 0).unwrap()),
                started: Utc::now(),
                handover: "handover".into(),
                pane: "w:1".into(),
            },
        )
        .await
        .unwrap();
        let started = rotation_start(&ctx, &me, &cfg, "w:1", &mux::Mux::herdr("/missing"))
            .await
            .unwrap();
        assert_eq!(started.attempt, 2);
        let s = seed.state().await.unwrap();
        assert!(
            matches!(
                s.rotations.get(&me.id),
                Some(crate::state::Rotation::Failed { attempt: 1, .. })
            ),
            "the legacy recovery folds against the current coordinator: {:?}",
            s.rotations
        );
        assert!(
            s.mail
                .values()
                .any(|m| m.msg.reference == "coordinator-rotate"
                    && m.msg
                        .text
                        .contains(&format!("rotation of {} attempt 1", me.id))),
            "the tell names the agent it was reported as: {:?}",
            s.mail.values().map(|m| &m.msg).collect::<Vec<_>>()
        );
        server.abort();
    }

    /// A dead finish child whose replacement is already the caller is a completed rotation,
    /// never a recovered failure. The CLI reader applies the same incarnation proof as the host
    /// before it may consume the dead pid.
    #[tokio::test]
    async fn a_dead_childs_new_incarnation_is_not_reported_as_a_failure_by_a_retry() {
        let dir = tempfile::tempdir().unwrap();
        let (ctx, me, seed, server, session) = rotation_rig(&dir).await;
        let cfg = dir.path().join("cfg");
        std::fs::create_dir_all(&cfg).unwrap();
        std::fs::write(rotate::handover_path(&cfg), "handover").unwrap();
        std::fs::write(rotate::rotating_path(&cfg), "old handover").unwrap();
        rotate::update_rotation(
            &cfg,
            &rotate::RotationEvent::Start {
                session: "old-session".into(),
                attempt: 1,
                agent: me.id.clone(),
                pid: 999_999,
                pid_started: Some(DateTime::from_timestamp(1_700_000_000, 0).unwrap()),
                started: Utc::now(),
                handover: "handover".into(),
                pane: "w:1".into(),
            },
        )
        .await
        .unwrap();
        for step in [
            rotate::Step::ExitSent {
                dialog_answered: false,
            },
            rotate::Step::OldGone,
        ] {
            rotate::update_rotation(
                &cfg,
                &rotate::RotationEvent::Step {
                    attempt: 1,
                    session: "old-session".into(),
                    step,
                },
            )
            .await
            .unwrap();
        }
        let started = rotation_start(&ctx, &me, &cfg, "w:1", &mux::Mux::herdr("/missing"))
            .await
            .unwrap();
        assert_eq!(started.attempt, 2, "the caller asked for another rotation");
        assert_eq!(started.session, session);
        assert!(
            cfg.join("coordinator-handover.md.used").exists(),
            "the dead child's handover is consumed before the new attempt"
        );
        let s = seed.state().await.unwrap();
        assert!(
            !matches!(
                s.rotations.get(&me.id),
                Some(crate::state::Rotation::Failed { .. })
            ),
            "the successful incarnation is not failed: {:?}",
            s.rotations
        );
        assert!(
            !s.mail
                .values()
                .map(|m| &m.msg)
                .any(|m| m.reference == "coordinator-rotate" && m.kind == "BLOCKED"),
            "no failure tell: {:?}",
            s.mail.values().map(|m| &m.msg).collect::<Vec<_>>()
        );
        server.abort();
    }

    /// Herdr seeing an agent in the pane past durable `OldGone` is the same success proof for a
    /// CLI reader as it is for the host, even before the replacement's `agent.up` folds. Without
    /// it a retry reports the successful rotation as a dead-child failure. The caller, still seen
    /// in the rotated session, cannot start the next attempt until its own `agent.up` folds.
    #[tokio::test]
    async fn a_cli_reader_takes_an_agent_in_the_past_exit_pane_as_the_rotation_success() {
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

        let dir = tempfile::tempdir().unwrap();
        let (ctx, me, seed, server, session) = rotation_rig(&dir).await;
        let cfg = dir.path().join("cfg");
        std::fs::create_dir_all(&cfg).unwrap();
        std::fs::write(rotate::handover_path(&cfg), "handover").unwrap();
        std::fs::write(rotate::rotating_path(&cfg), "old handover").unwrap();
        rotate::update_rotation(
            &cfg,
            &rotate::RotationEvent::Start {
                session: session.clone(),
                attempt: 1,
                agent: me.id.clone(),
                pid: 999_999,
                pid_started: Some(DateTime::from_timestamp(1_700_000_000, 0).unwrap()),
                started: Utc::now(),
                handover: "handover".into(),
                pane: "w:1".into(),
            },
        )
        .await
        .unwrap();
        for step in [
            rotate::Step::ExitSent {
                dialog_answered: false,
            },
            rotate::Step::OldGone,
        ] {
            rotate::update_rotation(
                &cfg,
                &rotate::RotationEvent::Step {
                    attempt: 1,
                    session: session.clone(),
                    step,
                },
            )
            .await
            .unwrap();
        }
        let sock = dir.path().join("herdr.sock");
        let listener = tokio::net::UnixListener::bind(&sock).unwrap();
        let fake = tokio::spawn(async move {
            loop {
                let (stream, _) = listener.accept().await.unwrap();
                tokio::spawn(async move {
                    let (rd, mut wr) = stream.into_split();
                    if let Ok(Some(_line)) = BufReader::new(rd).lines().next_line().await {
                        let body = serde_json::json!({
                            "result": { "agent": { "agent": "claude", "agent_status": "working" } }
                        });
                        wr.write_all(
                            format!(
                                "{body}
"
                            )
                            .as_bytes(),
                        )
                        .await
                        .unwrap();
                    }
                });
            }
        });
        let err = rotation_start(&ctx, &me, &cfg, "w:1", &mux::Mux::herdr(&sock))
            .await
            .unwrap_err();
        assert!(
            err.to_string().contains("again"),
            "a caller still seen in the rotated session is asked to wait for its agent.up: {err:#}"
        );
        assert!(
            matches!(
                rotate::read_rotation(&cfg).await.unwrap(),
                rotate::Rotation::Done { attempt: 1, .. }
            ),
            "the pane's agent completed the rotation"
        );
        assert!(
            cfg.join("coordinator-handover.md.used").exists(),
            "the proved replacement consumed the handover"
        );
        let s = seed.state().await.unwrap();
        assert!(
            !matches!(
                s.rotations.get(&me.id),
                Some(crate::state::Rotation::Failed { .. })
            ),
            "the pane's replacement is not reported as a failure: {:?}",
            s.rotations
        );
        assert!(
            !s.mail
                .values()
                .map(|m| &m.msg)
                .any(|m| m.reference == "coordinator-rotate" && m.kind == "BLOCKED"),
            "no failure tell: {:?}",
            s.mail.values().map(|m| &m.msg).collect::<Vec<_>>()
        );
        fake.abort();
        server.abort();
    }

    /// A fresh incarnation started by hand must not wait for the host's next minute before it
    /// can rotate: the rotation file's stale `Failed` session is reset by the same incarnation
    /// proof the host uses.
    #[tokio::test]
    async fn a_new_incarnation_can_rotate_after_a_failure_without_the_host() {
        let dir = tempfile::tempdir().unwrap();
        let (ctx, me, _seed, server, session) = rotation_rig(&dir).await;
        let cfg = dir.path().join("cfg");
        std::fs::create_dir_all(&cfg).unwrap();
        std::fs::write(rotate::handover_path(&cfg), "handover").unwrap();
        rotate::update_rotation(
            &cfg,
            &rotate::RotationEvent::Start {
                session: "old-session".into(),
                attempt: 1,
                agent: me.id.clone(),
                pid: 999_999,
                pid_started: Some(DateTime::from_timestamp(1_700_000_000, 0).unwrap()),
                started: Utc::now(),
                handover: "handover".into(),
                pane: "w:1".into(),
            },
        )
        .await
        .unwrap();
        rotate::update_rotation(
            &cfg,
            &rotate::RotationEvent::Fail {
                attempt: 1,
                session: "old-session".into(),
                reason: "the old session stayed".into(),
                at_shell: false,
                at: Utc::now(),
            },
        )
        .await
        .unwrap();
        let started = rotation_start(&ctx, &me, &cfg, "w:1", &mux::Mux::herdr("/missing"))
            .await
            .unwrap();
        assert_eq!(started.session, session);
        assert_eq!(started.attempt, 2);
        assert!(matches!(
            rotate::read_rotation(&cfg).await.unwrap(),
            rotate::Rotation::Rotating { attempt: 2, .. }
        ));
        server.abort();
    }

    /// A detached finish child can fail before its attempt enters the rotation file (here:
    /// the role is gone). The parent already promised a tell, so that failure is reported
    /// instead of living only in the rotation log.
    #[tokio::test]
    async fn a_rotation_that_cannot_start_reports_before_the_finish_child_exits() {
        let dir = tempfile::tempdir().unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let app = hub::router(
            hub::Hub::new(Store::open(&dir.path().join("hub.db")).unwrap()).unwrap(),
            "tok".into(),
        );
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let token = dir.path().join("token");
        std::fs::write(&token, "tok").unwrap();
        let data = dir.path().join("data");
        std::fs::create_dir_all(&data).unwrap();
        let seed = Client::new(&base, "tok".into(), data.join("spool"));
        let c = "agent:h/s/coordinator";
        seed.write(&Envelope::new(
            Actor {
                kind: ActorKind::Host,
                id: "host:h".into(),
            },
            "p",
            Known::AgentUp(AgentUp {
                agent: c.into(),
                host: "h".into(),
                kind: Some("claude".into()),
                state: AgentState::Idle,
                pane: Some("w:1".into()),
            }),
        ))
        .await
        .unwrap();
        let cli = Cli::try_parse_from([
            "agent-fleet",
            "--hub",
            &base,
            "--token-file",
            token.to_str().unwrap(),
            "--as",
            c,
            "--project",
            "p",
            "coordinator",
            "rotate",
        ])
        .unwrap();
        let ctx = Ctx {
            cli,
            paths: Paths { dir: data },
        };
        let me = Actor {
            kind: ActorKind::Agent,
            id: c.into(),
        };
        let cfg = dir.path().join("cfg");
        std::fs::create_dir_all(&cfg).unwrap();
        let err = rotation_start_or_report(&ctx, &me, &cfg, "w:1", &mux::Mux::herdr("/missing"))
            .await
            .unwrap_err();
        assert!(err.to_string().contains("root-coordinator"), "{err:#}");
        let s = seed.state().await.unwrap();
        assert!(
            s.mail.values().map(|m| &m.msg).any(|m| {
                m.to == COORDINATOR
                    && m.kind == "BLOCKED"
                    && m.reference == "coordinator-rotate"
                    && m.text.contains("before a new attempt started")
                    && m.text.contains("root-coordinator")
            }),
            "the pre-start failure is a BLOCKED tell: {:?}",
            s.mail.values().map(|m| &m.msg).collect::<Vec<_>>()
        );
        server.abort();
    }

    /// #414: the session that runs `coordinator rotate` acks its own ROTATE nudge, so the host
    /// never types it into the next session; any other tell carries over to that session, and
    /// its read there ends the retransmits.
    #[test]
    fn a_rotate_acks_its_nudge_and_the_next_session_reads_the_rest() {
        let now = chrono::Utc::now();
        let ev = |id: &str, actor: Actor, re: Option<&str>, mins: i64, body| {
            let mut e = Envelope::new(actor, "p", body);
            e.id = id.into();
            e.re = re.map(str::to_string);
            let mut e = e.into_event();
            e.ts = now - chrono::Duration::minutes(mins);
            e
        };
        let c = "agent:h/s/coordinator";
        let agent = |id: &str| Actor {
            kind: ActorKind::Agent,
            id: id.into(),
        };
        let host = Actor {
            kind: ActorKind::Host,
            id: "host:h".into(),
        };
        let tell = |id: &str, kind: &str, mins| {
            ev(
                id,
                host.clone(),
                None,
                mins,
                Known::MsgSent(MsgSent {
                    to: c.into(),
                    kind: kind.into(),
                    reference: "r".into(),
                    text: id.into(),
                    closes: Vec::new(),
                    group: None,
                    answer_by: None,
                }),
            )
        };
        let delivered = |id: &str, re: &str, mins| {
            ev(
                id,
                host.clone(),
                Some(re),
                mins,
                Known::MsgDelivered(MsgDelivered {
                    to: c.into(),
                    observed: AgentState::Idle,
                    rung: None,
                    attempts: Some(1),
                    ack: true,
                    session: None,
                    taken: false,
                }),
            )
        };
        let up = |id: &str, mins| {
            ev(
                id,
                host.clone(),
                None,
                mins,
                Known::AgentUp(AgentUp {
                    agent: c.into(),
                    host: "h".into(),
                    kind: Some("claude".into()),
                    state: AgentState::Idle,
                    pane: None,
                }),
            )
        };
        let mut s = State::fold(&[
            up("u0", 60),
            tell("rot", rotate::NUDGE_KIND, 40),
            delivered("d1", "rot", 39),
            tell("ask", "ASK", 38),
            delivered("d2", "ask", 37),
        ]);
        let mut folded = s.clone();
        assert!(
            folded
                .mail
                .get_mut("rot")
                .unwrap()
                .apply(crate::tell::MailEvent::Digest { digest: "batch" })
        );
        let folded_acks = rotate_acks(&folded, &agent(c), "p", now);
        assert_eq!(folded_acks.len(), 1, "only the digested nudge");
        assert_eq!(folded_acks[0].re.as_deref(), Some("rot"));
        let acks = rotate_acks(&s, &agent(c), "p", now);
        assert_eq!(acks.len(), 1, "the nudge alone");
        assert_eq!(acks[0].re.as_deref(), Some("rot"));
        for a in acks {
            s.apply(&a.into_event());
        }
        // The rotation: same name, a new session.
        s.apply(&ev(
            "down",
            host.clone(),
            None,
            30,
            Known::AgentDown(AgentDown {
                agent: c.into(),
                reason: Some("agent left the pane".into()),
                session: None,
            }),
        ));
        s.apply(&up("u1", 29));
        assert!(
            !s.unread().contains_key("rot"),
            "never rung into the next session"
        );
        assert!(s.unread().contains_key("ask"), "other tells carry over");
        for a in read_acks(&s, &agent(c), "p", now) {
            s.apply(&a.into_event());
        }
        assert!(s.unread().is_empty() && s.mail["ask"].ended().is_some());
    }
}

/// What `repo add` was told, or asked, of where the repository is.
#[derive(PartialEq)]
enum OnForge {
    /// Nothing said: `origin` or the settings say it.
    Unsaid,
    None,
    Server(setup::OnServer),
}

/// From the flags; on a terminal, what they did not say is asked, and only for an `origin` that
/// is not on GitHub and has no entry. Nothing asks for the token.
fn on_server(
    dir: &std::path::Path,
    repo: &str,
    checkout: &std::path::Path,
    no_forge: bool,
    forge: &Option<String>,
    url: &Option<String>,
    required_jobs: &[String],
) -> Result<OnForge> {
    let person = std::io::stdin().is_terminal() && std::io::stdout().is_terminal();
    let kind = match forge {
        Some(kind) => kind.clone(),
        None if !no_forge && person && setup::unknown_forge(dir, repo, checkout) => {
            println!("This origin is not on GitHub.");
            ask("Which server holds it (gitlab, onedev, none)", "")?
        }
        None => return Ok(OnForge::Unsaid),
    };
    match kind.as_str() {
        "none" => return Ok(OnForge::None),
        "gitlab" | "onedev" => {}
        other => bail!("{other:?} is not gitlab, onedev or none"),
    }
    let offered =
        crate::forge::origin(checkout).and_then(|o| crate::forge::connect::offered_url(&o));
    let url = match url {
        Some(url) => url.clone(),
        None if person => ask("The project's address", offered.as_deref().unwrap_or(""))?,
        None => bail!(
            "--forge {kind} needs the project's address: `agent-fleet repo add {repo} {} --forge {kind} --url {}`",
            checkout.display(),
            offered.as_deref().unwrap_or("https://<server>/<project>")
        ),
    };
    let mut required_jobs = required_jobs.to_vec();
    if required_jobs.is_empty() && person && forge.is_none() {
        let said = ask(
            "The jobs a merge needs green, separated by commas (none: nothing is merged)",
            "",
        )?;
        let jobs = said.split(',').map(str::trim).filter(|j| !j.is_empty());
        required_jobs = jobs.map(str::to_string).collect();
    }
    Ok(OnForge::Server(setup::OnServer {
        kind,
        url,
        required_jobs,
    }))
}

fn ask(question: &str, default: &str) -> Result<String> {
    use std::io::Write as _;
    print!("{question} [{default}]: ");
    std::io::stdout().flush()?;
    let mut said = String::new();
    std::io::stdin().read_line(&mut said)?;
    let said = said.trim();
    Ok(if said.is_empty() { default } else { said }.to_string())
}

#[cfg(test)]
mod by_hand_tests {
    use super::*;
    use serde_json::json;
    use std::path::Path;

    /// #3163: the host began a try between the command's first look and its note.
    #[tokio::test]
    async fn a_start_by_hand_gives_way_to_a_try_of_the_host() {
        let d = tempfile::tempdir().unwrap();
        let id = "agent:h/s/coordinator";
        let note = || starts::coordinator(d.path(), id, "omp", &[], Path::new("/by-hand"));
        note_start_by_hand(d.path(), d.path(), id, note).unwrap();
        let noted = |want: bool| {
            let is = matches!(starts::read(d.path(), id), starts::Read::Found(r) if r.folder == "/by-hand");
            assert_eq!(is, want);
        };
        noted(true);
        starts::remove(d.path(), id);
        let me = std::process::id();
        let vacancy = json!({ "agent": id, "pane": "w:1", "since": chrono::Utc::now(),
            "reason": "r", "handover": "" });
        let rotating = json!({ "state": "rotating", "attempt": 2, "session": "s", "agent": id,
            "pid": me, "pid_started": rotate::process_started(me), "started": chrono::Utc::now(),
            "step": { "step": "exit_sent", "dialog_answered": false }, "handover": "",
            "pane": "w:1", "again": vacancy });
        std::fs::write(rotate::rotation_path(d.path()), rotating.to_string()).unwrap();
        assert!(rotate::start_under_way(d.path()));
        assert!(note_start_by_hand(d.path(), d.path(), id, note).is_err());
        noted(false);
    }
}
