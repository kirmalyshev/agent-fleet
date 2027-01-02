//! Taking agents and their leftovers down: `sweep` asks the hosts to sweep, `keep` exempts a
//! process, `retire` retires an agent or a tree, `restart` restarts an agent's program.

use crate::event::Level;
use crate::*;

/// Who asks for a sweep or a restart: any agent, and a person outside a pane as this machine's
/// host. In a pane, and in a chat that is nobody (#2193), a failed identity lookup is an error:
/// the ask must not be written as the host (#527).
pub(crate) async fn asker(ctx: &Ctx) -> Result<Actor> {
    let in_pane = matches!(std::env::var("HERDR_ENV").as_deref(), Ok("1"));
    match ctx.me().await {
        Ok(a) => Ok(a),
        Err(e) if in_pane || crate::seat::marked() => Err(e),
        Err(_) => Ok(Actor {
            kind: ActorKind::Host,
            id: format!("host:{}", ctx.host_name()),
        }),
    }
}

/// What `sweep` says while it waits (#2965). A host starts the sweep at one of its scans and
/// answers at a later one.
fn waiting(hosts: &[String]) -> String {
    format!(
        "asked {}; waiting for the sweep. It often takes about {} minutes; after {} this command \
         stops waiting and the sweep goes on.",
        hosts.join(", "),
        2 * crate::scan::EVERY.as_secs() / 60,
        crate::sweep::ASK_WAIT.as_secs() / 60,
    )
}

pub(crate) async fn sweep(ctx: &Ctx, now: DateTime<Utc>) -> Result<()> {
    let Cmd::Sweep { host } = &ctx.cli.cmd else {
        unreachable!()
    };
    let s = ctx.client()?.state().await?;
    // Up = a `host.health` in the last 3 minutes, as for `self-update`.
    let up: Vec<String> = s
        .hosts
        .iter()
        .filter(|(_, h)| now - h.ts < chrono::Duration::minutes(3))
        .map(|(name, _)| name.clone())
        .collect();
    let hosts = match &host {
        Some(h) if up.contains(h) => vec![h.clone()],
        Some(h) => bail!("host {h} has not reported in the last 3 minutes"),
        None if up.is_empty() => bail!("no host has reported in the last 3 minutes"),
        None => up,
    };
    let by = asker(ctx).await?;
    if let Some(wait) = crate::sweep::ask_floor_left(&s, host.as_deref(), now) {
        bail!(
            "a sweep was asked {} s ago; ask again in {} s (the floor is {} min)",
            crate::sweep::ASK_FLOOR.as_secs() - wait.as_secs(),
            wait.as_secs(),
            crate::sweep::ASK_FLOOR.as_secs() / 60
        );
    }
    let body = Known::SweepRequested(crate::event::SweepRequested { host: host.clone() });
    let id = ctx.write(Envelope::new(by, &ctx.cli.project, body)).await?;
    eprintln!("{}", waiting(&hosts));
    let client = ctx.client()?;
    crate::sweep::wait_asked(
        || client.state(),
        &id,
        &hosts,
        std::time::Duration::from_secs(2),
        crate::sweep::ASK_WAIT,
        |h, r| println!("== {h}\n{r}\n"),
    )
    .await?;
    Ok(())
}

pub(crate) async fn keep(ctx: &Ctx, now: DateTime<Utc>) -> Result<()> {
    let Cmd::Keep {
        pid,
        why,
        until,
        for_agent,
    } = &ctx.cli.cmd
    else {
        unreachable!()
    };
    if why.trim().is_empty() {
        bail!("--why says what the process is for");
    }
    if until.is_some_and(|u| u <= now) {
        bail!("--until is already past");
    }
    let host = ctx.host_name();
    let procs = scan::Procs::read();
    let Some(p) = procs.0.get(pid) else {
        bail!("pid {pid}: {}", kill::GONE);
    };
    let Some(started) = p.started else {
        bail!("pid {pid}: no start time; a keep cannot pin it against pid reuse");
    };
    let Some(cwd) = p
        .cwd
        .clone()
        .or_else(|| scan::cwd_of(*pid))
        .map(|c| scan::real(&c))
    else {
        bail!("pid {pid}: where it runs is unreadable — whose process is this?");
    };
    let state = ctx.state().await?;
    let here = || state.worktrees.values().filter(|w| w.state.host == host);
    let trees: Vec<String> = here().map(|w| scan::real(&w.state.path)).collect();
    let mains: Vec<String> = here()
        .filter(|w| scan::real(&w.state.path) == scan::real(&w.state.repo))
        .map(|w| scan::real(&w.state.path))
        .collect();
    let assigned: Vec<(String, Option<String>)> = state
        .assigned_worktree_details(&host)
        .into_iter()
        // A tree a reviewer borrows stays its author's (#582).
        .filter(|a| !a.borrowed)
        .map(|a| (a.agent, a.worktree.map(|t| scan::real(&t))))
        .collect();
    let me = ctx.me().await?;
    let known = |id: &str| state.agents.contains_key(id);
    kill::keep_parties(&me.id, &me.id, &known).map_err(|e| anyhow::anyhow!("{e}"))?;
    // Its marks first, by the name that agent has now, then its folder (#3083).
    let claim = {
        let attrib = scan::Attrib::of(&state, &host, &procs, Vec::new(), scan::env_mark);
        kill::Claim::of(&state, &me.id, attrib.whose(&procs, *pid))
    };
    let tree_owner = claim
        .owner(&me.id)
        .or_else(|| kill::tree_owner(&assigned, &trees, &mains, &cwd));
    if tree_owner.is_none() && claim == kill::Claim::Unread {
        eprintln!(
            "pid {pid}: its environment cannot be read and its folder names no one agent: kept \
             on your word"
        );
    }
    // --for resolves like tell's agent names, and only where it applies: a short name
    // names an up agent, a full id needs no lookup, an unknown name is refused.
    let for_agent = match (tree_owner.is_none(), for_agent) {
        (true, Some(name)) => Some(ctx.resolve_agent(name).await?),
        _ => for_agent.clone(),
    };
    let owner = kill::keep_owner(
        *pid,
        tree_owner,
        for_agent.as_deref(),
        &me.id,
        state.roles.get(&me.id).map(|r| r.level),
        |o| state.chain(o).contains(&me.id.as_str()),
    )
    .map_err(|e| anyhow::anyhow!("{e}"))?;
    kill::keep_parties(&me.id, &owner, &known).map_err(|e| anyhow::anyhow!("{e}"))?;
    ctx.write(Envelope::new(
        me,
        &ctx.cli.project,
        Known::ProcessKept(ProcessKept {
            host,
            pid: *pid,
            agent: owner,
            why: why.clone(),
            until: *until,
            started,
            start: p.start.clone(),
            cwd: Some(cwd),
        }),
    ))
    .await?;
    Ok(())
}

/// How long the answer is waited for: the request's own age limit, and the time the host holds
/// a refusal back.
const GIVEUP_ANSWER: std::time::Duration = std::time::Duration::from_secs(14 * 60);

/// `retire --worktree <path> --give-up --host <other>`: `giveup.requested`, and its result.
async fn give_up_there(ctx: &Ctx, on: &str, wt: &str, card: Option<&str>) -> Result<()> {
    if !std::path::Path::new(wt).is_absolute() {
        bail!("{wt}: give the full path of the tree on {on}");
    }
    // Who asks is the proof that lets a tree go, as for the local form: the pane's agent, never
    // what `--as` or `AGENT_FLEET_AGENT` says, else this machine's host.
    let in_pane = matches!(std::env::var("HERDR_ENV").as_deref(), Ok("1"));
    let host = ctx.host_name();
    let by = match crate::signal::who(&host).await {
        Some((id, _)) => Actor {
            kind: ActorKind::Agent,
            id,
        },
        None if in_pane || crate::seat::marked() => {
            bail!("who is asking? the agent of this pane cannot be read")
        }
        None => Actor {
            kind: ActorKind::Host,
            id: format!("host:{host}"),
        },
    };
    let client = ctx.client()?;
    // As `sweep`: a host that is down, or mistyped, is said now and not after the whole wait.
    let now = chrono::Utc::now();
    if (client.state().await?.hosts.get(on))
        .is_none_or(|h| now - h.ts >= chrono::Duration::minutes(3))
    {
        bail!("host {on} has not reported in the last 3 minutes");
    }
    let body = Known::GiveupRequested(crate::event::GiveupRequested {
        host: on.into(),
        path: wt.into(),
    });
    let mut asked = Envelope::new(by, &ctx.cli.project, body);
    asked.re = card.map(str::to_string);
    let id = ctx.write(asked).await?;
    eprintln!("asked {on}; waiting for its answer");
    let poll = std::time::Duration::from_secs(2);
    let Some(got) = wait_giveup(|| client.state(), &id, poll, GIVEUP_ANSWER).await? else {
        bail!("{on} has not answered: is its host agent up? Request {id}");
    };
    if got.ok {
        println!("{}", got.text);
        return Ok(());
    }
    eprintln!("{}", got.text);
    std::process::exit(1);
}

/// The answer to the `giveup.requested` `id`, or None after `max`.
async fn wait_giveup<F, Fut>(
    state: F,
    id: &str,
    poll: std::time::Duration,
    max: std::time::Duration,
) -> Result<Option<crate::event::GiveupResult>>
where
    F: Fn() -> Fut,
    Fut: std::future::Future<Output = Result<crate::state::State>>,
{
    let started = std::time::Instant::now();
    loop {
        // A hub hiccup is retried until the deadline: the request is already written.
        match state().await {
            Ok(s) => {
                if let Some(r) = s.giveups.get(id).and_then(|g| g.result.clone()) {
                    return Ok(Some(r));
                }
                if started.elapsed() >= max {
                    return Ok(None);
                }
            }
            Err(e) if started.elapsed() >= max => return Err(e),
            Err(_) => {}
        }
        tokio::time::sleep(poll).await;
    }
}

/// Whether this command is a person's own (#2674); `Err` says why it is taken for an agent's.
pub(crate) fn person() -> Result<(), String> {
    crate::kill::person_here()
}

/// Whether the machine's fleet.toml lets agents retire by hand. Unread counts as not.
fn by_agents(ctx: &Ctx) -> bool {
    let file = crate::fleet_config::machine_dir(&ctx.cli.instance).map(|d| d.join("fleet.toml"));
    let cfg = file
        .and_then(|f| std::fs::read_to_string(f).ok())
        .and_then(|s| crate::fleet_config::FleetConfig::parse(&s).ok());
    matches!(
        cfg.and_then(|c| c.retire),
        Some(crate::fleet_config::Retire::Table(t)) if t.by_agents
    )
}

/// Deleting unsaved work is a person's own command (#2674): no agent's, with no card and under
/// no setting. Refused on the flag, not on a look at the tree: a look is stale by the time of
/// the delete, and a clean tree goes without it.
fn delete_is_a_persons(
    decide: Option<retire::Decide>,
    person: impl FnOnce() -> Result<(), String>,
) -> Result<()> {
    if !matches!(decide, Some(retire::Decide::Delete)) {
        return Ok(());
    }
    person().map_err(|why| {
        anyhow::anyhow!(
            "nothing was retired: deleting unsaved work is a person's own command; use \
             --decide=stash, which loses nothing, or --decide=keep ({why}). {PERSON}"
        )
    })
}

/// What a refusal tells whoever ran the command.
const PERSON: &str = "A person runs it in a terminal of their own, outside every agent.";

/// The hub's state, never the local copy: an agent's retire is refused while the hub is away.
async fn hub_state(ctx: &Ctx) -> Result<State> {
    let client = ctx.client()?;
    client.state().await.context(
        "nothing was retired: an agent's retire is checked against the hub, which does not answer",
    )
}

/// Refuses an agent's `retire <agent>` that `by_agent_may` does not let through.
async fn gate(
    ctx: &Ctx,
    agent: &str,
    by: &str,
    card: Option<&str>,
    plain: bool,
) -> Result<Option<String>> {
    let Err(why) = person() else {
        return Ok(None);
    };
    if by_agents(ctx) {
        return Ok(None);
    }
    let state = hub_state(ctx).await?;
    let now = chrono::Utc::now();
    match by_agent_may(&state, by, agent, card, plain, now) {
        Ok(ask) => {
            // What it leaves open is named, or nobody would think of it again (#3010).
            if ask.is_some() && !state.nobodys(agent).is_empty() {
                eprintln!("{}: give it on", crate::idle::given_up(&state, agent));
            }
            Ok(ask)
        }
        Err((mut refused, next)) => {
            if refused.contains(crate::idle::NOT_RESTED) {
                refused.push_str(&state_changes(ctx, &state, agent, now).await);
            }
            anyhow::bail!("nothing was retired: {refused} ({why}). {next} {PERSON}")
        }
    }
}

/// The state changes of `agent` the log holds of the last 5 minutes, to end a refusal for want
/// of rest with: a state that flips is then told from one that has just stopped (#2838). Empty
/// when the log does not answer: the refusal stands without it.
async fn state_changes(
    ctx: &Ctx,
    state: &State,
    agent: &str,
    now: chrono::DateTime<chrono::Utc>,
) -> String {
    let since = now - crate::quiet::QUIET_BEFORE_RETIRE;
    let read = async {
        ctx.client()?
            .events_of(
                &["agent.state", "agent.up"],
                crate::room::cursor(state, since),
            )
            .await
    };
    read.await
        .map(|events| said_changes(&events, agent, since))
        .unwrap_or_default()
}

fn said_changes(
    events: &[crate::event::Event],
    agent: &str,
    since: chrono::DateTime<chrono::Utc>,
) -> String {
    use crate::event::{Body, Known};
    let changes: Vec<String> = events
        .iter()
        .filter(|e| e.ts >= since)
        .filter_map(|e| {
            let state = match &e.body {
                Body::Known(Known::AgentState(d)) if d.agent == agent => d.state,
                Body::Known(Known::AgentUp(d)) if d.agent == agent => d.state,
                _ => return None,
            };
            let state = format!("{state:?}").to_lowercase();
            Some(format!("{} {state}", e.ts.format("%H:%M:%SZ")))
        })
        .collect();
    // A flipping agent writes many: the newest say it.
    let newest = &changes[changes.len().saturating_sub(12)..];
    match newest {
        [] => String::new(),
        _ => format!("; its state changes since then: {}", newest.join(", ")),
    }
}

/// Whether `by` may retire `agent`: with a good card (`Ok(None)`), or, with none, as an agent
/// above it asking for the cleanup now (`Some`: the idle stretch the ask is about, #2674).
/// `plain`: no `--decide` and no `--replace-lead`. `Err`: why not, and what to do instead.
/// Only the root coordinator is told of the card: the operator is not asked such things.
fn by_agent_may(
    state: &State,
    by: &str,
    agent: &str,
    card: Option<&str>,
    plain: bool,
    now: chrono::DateTime<chrono::Utc>,
) -> Result<Option<String>, (String, String)> {
    if state.retires_setup_probe(by, agent) {
        return Ok(None);
    }
    let above = state.chain(agent).contains(&by);
    let root = state
        .roles
        .get(by)
        .is_some_and(|r| r.level == Level::RootCoordinator);
    let refused = match card {
        Some(card) => match state.card_to_retire(card, agent) {
            Ok(()) => return Ok(None),
            Err(e) => e,
        },
        None if above && !plain => {
            "with no card a lead retires only with no --decide and no --replace-lead".into()
        }
        None if above => {
            let missing = crate::idle::cleanup_missing(state, agent, by, now);
            match state.agents.get(agent) {
                _ if !missing.is_empty() => format!(
                    "with no card a lead retires only an agent the cleanup would take: {}",
                    missing.join("; ")
                ),
                Some(_) if state.retire_open(agent) => "a retire of it is already open".into(),
                Some(a) => return Ok(Some(a.stretch().to_rfc3339())),
                None => "it is not up".into(),
            }
        }
        None => "an agent retires another only with the person's yes".into(),
    };
    // #1390: the end of a replaced agent is its host's, never a question to the person.
    if let Some(closes) = crate::idle::replaced_closes(state, agent, now) {
        let why = match card.is_some() || above {
            true => refused,
            false => "an agent retires another only as its lead".into(),
        };
        return Err((why, format!("{closes}.")));
    }
    let leaves = crate::idle::cleanup_leaves(state, agent, now);
    let next = if root && leaves {
        format!(
            "The cleanup does not take it by itself. If it has to go by hand: agent-fleet ask \
             retire {agent} '<why>', then agent-fleet retire {agent} --card <id>."
        )
    } else if root {
        format!(
            "Close its task and the cleanup takes the agent. If it has to go by hand: \
             agent-fleet ask retire {agent} '<why>', then agent-fleet retire {agent} --card <id>."
        )
    } else if above {
        match crate::idle::at_prompt(state, agent, now) {
            Some(p) if crate::idle::only_waits(state, agent, by, now) => format!(
                "Run it again in {} min{}.",
                (p.left.num_seconds() + 59) / 60,
                if leaves {
                    ""
                } else {
                    ", or leave it to the cleanup"
                }
            ),
            // Nothing is read or answered at a prompt: only what is done from outside clears.
            Some(_) => "Its open task, its tree, the agents it leads and another sender's \
                        message are dealt with from outside its window; else ask the \
                        coordinator."
                .into(),
            None if leaves => "Clear that and run it again: the cleanup does not take it by \
                               itself; unsure: ask the coordinator."
                .into(),
            None => "Clear that and run it again, or leave it to the cleanup; unsure: ask the \
                     coordinator."
                .into(),
        }
    } else {
        "Ask its lead.".into()
    };
    Err((refused, next))
}

/// Why the hub holds no retire for an ask just written: the fold drops a rule's ask of an
/// agent that worked meanwhile, and one like it while another is open.
fn not_asked(state: &State, agent: &str) -> &'static str {
    if !state.agents.contains_key(agent) {
        "it is not up any more"
    } else if state.retire_open(agent) {
        "a retire of it is already open"
    } else {
        "it has worked since it was found at rest"
    }
}

/// Refuses an agent's `retire --worktree` of the tree an agent is in.
async fn gate_tree(ctx: &Ctx, tree: &str) -> Result<()> {
    let Err(why) = person() else {
        return Ok(());
    };
    if by_agents(ctx) {
        return Ok(());
    }
    let state = hub_state(ctx).await?;
    let real = std::fs::canonicalize(tree).ok();
    let real = real
        .as_deref()
        .and_then(std::path::Path::to_str)
        .unwrap_or(tree);
    let host = ctx.host_name();
    let held = [tree, real]
        .into_iter()
        .find_map(|t| state.agent_in_tree(&host, t));
    match held {
        Some(agent) => bail!(
            "nothing was retired: {tree} is the tree of {agent}, and an agent retires another \
             only by `agent-fleet retire {agent} --card <id>` ({why}). {PERSON}"
        ),
        None => Ok(()),
    }
}

pub(crate) async fn retire(ctx: &Ctx) -> Result<()> {
    let Cmd::Retire {
        agent,
        worktree,
        decide,
        replace_lead,
        pane_only,
        result,
        give_up,
        host: on,
        card,
    } = &ctx.cli.cmd
    else {
        unreachable!()
    };
    if let Some(id) = result {
        return retire_result(ctx, id).await;
    }
    delete_is_a_persons(*decide, person)?;
    if let Some(wt) = worktree {
        // A card is carried out by the host, also this machine's own.
        if let Some(card) = card {
            let (true, Some(on)) = (*give_up, on) else {
                bail!("--card with a folder takes --give-up and --host <its machine>");
            };
            return give_up_there(ctx, on, wt, Some(card)).await;
        }
        if let Some(on) = on.as_ref().filter(|h| **h != ctx.host_name()) {
            return give_up_there(ctx, on, wt, None).await;
        }
        let state = ctx.state().await?;
        if !*give_up {
            gate_tree(ctx, wt).await?;
        }
        if *give_up {
            let host = ctx.host_name();
            let caller = crate::signal::who(&host).await.map(|(agent, _)| agent);
            let sock = std::env::var_os("HERDR_SOCKET_PATH").map(crate::mux::Mux::herdr);
            let (ok, text) = crate::leftovers::give_up(
                &state,
                &host,
                &ctx.paths.dir,
                crate::fleet_config::machine_dir(&ctx.cli.instance),
                sock.as_ref(),
                wt,
                caller.as_deref(),
            )
            .await;
            if ok {
                println!("{text}");
                return Ok(());
            }
            eprintln!("{text}");
            std::process::exit(1);
        }
        let done = retire::run_path(&retire::PathArgs {
            state: &state,
            wt,
            host: &ctx.host_name(),
            decide: *decide,
            machine: crate::fleet_config::machine_dir(&ctx.cli.instance),
            data_dir: &ctx.paths.dir,
            rule: false,
            given_up: None,
            persons_yes: person().is_ok(),
            prs: &crate::retire::gh_prs,
        })
        .await;
        if done.ok {
            println!("{}", done.text);
            tell_lead(ctx, done.blocked).await;
        } else {
            eprintln!("{}", done.text);
            tell_lead(ctx, done.blocked).await;
            std::process::exit(1);
        }
        return Ok(());
    }
    let agent = agent.as_ref().expect("clap requires one of them");
    let state = ctx.state().await?;
    let host = ctx.host_name();
    // Every retire by agent name goes through the hub, also of an agent on this host:
    // the request's fold pins the life it is about, and only the agent's host may write
    // the result that releases its tasks and keeps.
    let sweeps_before: std::collections::HashSet<String> = state.sweeps.keys().cloned().collect();
    let me = ctx.me().await?;
    let (project, mut req) = retire::request(
        &state,
        agent,
        &host,
        retire::How {
            decide: *decide,
            replace_lead: replace_lead.as_deref(),
            pane_only: *pane_only,
        },
        &ctx.cli.project,
        &me.id,
    )?;
    // As given: `ask_id` names open questions, and this one has its answer.
    let card = card.clone();
    let mut stretch = None;
    if !*pane_only {
        let plain = decide.is_none() && replace_lead.is_none();
        stretch = gate(ctx, &req.agent, &me.id, card.as_deref(), plain).await?;
        if stretch.is_some() {
            req.rule = Some(crate::state::TASK_ENDED_RULE.into());
        }
    }
    let target_agent = req.agent.clone();
    let target_host = req.host.clone();
    // A handoff-replaced incarnation is not the standing lead — the role moved with
    // the work; its pane close needs no --replace-lead (#699).
    let standing = retire::standing_lead(&state, &target_agent);
    let body = Known::RetireRequested(req);
    // A lead that leads nobody goes like any other once long at a prompt (#2891).
    if standing && replace_lead.is_none() && stretch.is_none() {
        // The answer is the standing-lead refusal, and the host's `retire.result`
        // is the logged refusal: don't hold the operator on a host that may be
        // down. Best-effort — the refusal stands whether the write lands or not.
        if let Err(e) = ctx.write(Envelope::new(me.clone(), &project, body)).await {
            eprintln!("the refusal was not logged: {e:#}");
        }
        eprintln!("standing lead; leads are not retired");
        std::process::exit(1);
    }
    if let Some(why) = retire::unheard(&state, &target_agent, &target_host, chrono::Utc::now()) {
        bail!("{agent}: {why}");
    }
    let mut e = Envelope::new(me, &project, body);
    e.re = stretch.or(card);
    let (ty, id) = (e.body.type_name(), e.id.clone());
    // The hub's append order is the life-pinning order: a spooled request the host has
    // not seen is not a retire this command can wait on, so it is sent or refused here.
    ctx.client()?.write_unspooled(&e).await.with_context(|| {
        format!("{ty} {id}: if the hub did take it, {target_host} still runs it")
    })?;
    println!("{ty} {id}");
    // Said at once: a retire the hub did not take is not queued, and no answer ever comes.
    if let Ok(now) = ctx.client()?.state().await
        && now.retire(&id).is_none()
    {
        bail!(
            "{agent}: nothing was asked: {}",
            not_asked(&now, &target_agent)
        );
    }
    // Another host's retire waits on its locks and hook, or on the host itself: queued, not
    // waited for (#1390).
    if target_host != host {
        eprintln!(
            "{agent}: queued for host {target_host}; read its answer with `agent-fleet retire --result {id}`"
        );
        return Ok(());
    }
    eprintln!("{agent}: asked host {target_host} to retire it");
    let done = retire::wait_result(&ctx.client()?, &id).await?;
    if done.ok {
        println!("{}", done.text);
        // The host asks the other hosts before it answers. The requests new since this
        // command's first state read are its own; no clock comparison across hosts is
        // needed.
        let asked = ctx
            .client()?
            .state()
            .await
            .inspect_err(|e| {
                eprintln!("the other hosts' answers about their trees are unknown: {e:#}")
            })
            .map(|s| {
                s.sweeps
                    .iter()
                    .filter(|(id, w)| {
                        !sweeps_before.contains(*id) && w.request.agent == target_agent
                    })
                    .map(|(id, w)| (w.request.host.clone(), id.clone()))
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        for line in retire::wait_sweeps(&ctx.client()?, &asked).await {
            println!("{line}");
        }
    } else {
        eprintln!("{}", done.text);
        std::process::exit(1);
    }
    Ok(())
}

/// The lead of the agent whose tree a retire by path left hears why (#2567), but for a lead that
/// ran it. The refusal stands whether the tell goes out or not.
async fn tell_lead(ctx: &Ctx, blocked: Option<crate::event::MsgSent>) {
    let Some(body) = blocked else { return };
    let sent = async {
        let me = ctx.me().await?;
        if me.id == body.to {
            return Ok(());
        }
        let e = Envelope::new(me, &ctx.cli.project, Known::MsgSent(body));
        ctx.write(e).await.map(drop)
    };
    if let Err(e) = sent.await {
        eprintln!("its lead was not told: {e:#}");
    }
}

/// `retire --result`: what a queued retire came to, and what the other hosts did with the
/// trees its agent left there. Fails while there is no answer.
async fn retire_result(ctx: &Ctx, id: &str) -> Result<()> {
    // Only shown: a busy hub is waited for, never replaced by a fold of the replica (#1374).
    let state = ctx.state_to_show().await?;
    let Some(r) = state.retire(id) else {
        bail!("no retire.requested {id} here: one is kept for 24 h");
    };
    let (agent, host) = (&r.request.agent, &r.request.host);
    let Some((outcome, text)) = r.closed() else {
        bail!("{agent}: no answer from host {host} yet");
    };
    let done = crate::event::RetireResult::new(agent.clone(), outcome, text.to_string());
    if !done.ok {
        eprintln!("{}", done.text);
        std::process::exit(1);
    }
    println!("{}", done.text);
    for w in state.sweeps.values() {
        if w.retire.as_deref() == Some(id) {
            let answer = w.result().map_or("no answer yet", |r| r.text.as_str());
            println!("on {}: {answer}", w.request.host);
        }
    }
    Ok(())
}

/// How long the CLI waits for a host's answer: the turn's end, the exit and the resume.
const RESTART_WAIT: std::time::Duration =
    std::time::Duration::from_secs((crate::restart::IDLE_BOUND_MIN + 15) * 60);

pub(crate) async fn restart(ctx: &Ctx) -> Result<()> {
    let Cmd::Restart { agent, all, mcp } = &ctx.cli.cmd else {
        unreachable!()
    };
    let state = ctx.state().await?;
    let by = asker(ctx).await?;
    let here = ctx.host_name();
    let ids: Vec<String> = match agent {
        Some(a) => vec![ctx.resolve_agent(a).await?],
        None => {
            debug_assert!(*all);
            let mine = state.agents.iter().filter(|(_, a)| a.host == here);
            mine.map(|(id, _)| id.clone()).collect()
        }
    };
    let mut skipped: Vec<String> = Vec::new();
    let mut left = ids.iter();
    let mut broke = None;
    for id in left.by_ref() {
        let name = crate::agent_id::short(id);
        if *all && *id == by.id {
            skipped.push(format!("{name}: the caller"));
            continue;
        }
        let Some(up) = state.agents.get(id) else {
            bail!("{name} is not up");
        };
        if !state.may_restart(by.kind, &by.id, id) {
            let why = format!("{name}: only itself, its lead chain or the root coordinator may");
            match all {
                true => skipped.push(why),
                false => bail!("{why}"),
            }
            continue;
        }
        if state
            .hosts
            .get(&up.host)
            .is_none_or(|h| chrono::Utc::now() - h.ts > chrono::Duration::minutes(3))
        {
            bail!("host {} has not reported in the last 3 minutes", up.host);
        }
        let body = Known::RestartRequested(crate::event::RestartRequested {
            agent: id.clone(),
            host: up.host.clone(),
            mcp: mcp.clone(),
            widen: None,
            more: None,
        });
        let e = Envelope::new(by.clone(), &ctx.cli.project, body);
        let request = e.id.clone();
        ctx.client()?.write_unspooled(&e).await?;
        // Waiting here would keep the turn open that the host waits to end.
        if *id == by.id {
            println!("{name} restarts once your turn ends: end it now");
            return Ok(());
        }
        eprintln!("asked host {} to restart {name}", up.host);
        let deadline = tokio::time::Instant::now() + RESTART_WAIT;
        let result = loop {
            let s = ctx.client()?.state().await.ok();
            let answered = s.and_then(|s| s.restarts.get(&request)?.result.clone());
            if answered.is_some() || tokio::time::Instant::now() >= deadline {
                break answered;
            }
            tokio::time::sleep(std::time::Duration::from_secs(2)).await;
        };
        let Some(r) = result else {
            broke = Some(format!(
                "{name}: host {} gave no answer (is its agent-fleet older than `restart`?)",
                up.host
            ));
            break;
        };
        match r.outcome {
            crate::event::RestartOutcome::Restarted => println!("{}", r.text),
            crate::event::RestartOutcome::Refused if *all => skipped.push(r.text),
            _ => {
                broke = Some(r.text);
                break;
            }
        }
    }
    if !skipped.is_empty() {
        println!("skipped:\n  {}", skipped.join("\n  "));
    }
    if let Some(why) = broke {
        let rest: Vec<&str> = left.map(|id| crate::agent_id::short(id)).collect();
        if !rest.is_empty() {
            eprintln!("stopped; not restarted: {}", rest.join(", "));
        }
        bail!("{why}");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    /// #2838: the refusal for want of rest names the changes it saw, of that agent and of the
    /// last 5 minutes alone.
    #[test]
    fn a_refusal_for_want_of_rest_names_the_state_changes() {
        use crate::event::{Actor, ActorKind, AgentState, AgentStateChanged, Envelope, Known};
        let since = chrono::Utc::now() - chrono::Duration::minutes(5);
        let say = |agent: &str, state, seconds| {
            let actor = Actor {
                kind: ActorKind::Host,
                id: "host:h".into(),
            };
            let body = Known::AgentState(AgentStateChanged {
                agent: agent.into(),
                state,
                session: None,
                bg_job: None,
            });
            let mut e = Envelope::new(actor, "p", body).into_event();
            e.ts = since + chrono::Duration::seconds(seconds);
            e
        };
        let events = [
            say("a", AgentState::Blocked, -1),
            say("b", AgentState::Blocked, 1),
            say("a", AgentState::Working, 2),
            say("a", AgentState::Done, 3),
        ];
        let said = super::said_changes(&events, "a", since);
        assert!(
            said.contains("working, ") && said.ends_with(" done"),
            "{said}"
        );
        assert!(!said.contains("blocked"), "{said}");
        assert_eq!(super::said_changes(&events, "c", since), "");
    }

    /// #2674: with no card only an agent above it may, and only of one the cleanup would take.
    #[test]
    fn only_a_lead_above_retires_with_no_card() {
        use crate::event::{Actor, ActorKind, Envelope, Known, Level};
        use crate::state::State;
        const A: &str = "agent:h/s/a";
        let now = chrono::Utc::now();
        let mut s = State::default();
        for (id, level, lead) in [
            ("agent:h/s/root", Level::RootCoordinator, None),
            ("agent:h/s/top", Level::DomainLead, Some("agent:h/s/root")),
            ("agent:h/s/lead", Level::DomainLead, Some("agent:h/s/top")),
            ("agent:h/s/other", Level::DomainLead, Some("agent:h/s/root")),
            ("agent:h/s/peer", Level::Implementer, Some("agent:h/s/lead")),
            (A, Level::Implementer, Some("agent:h/s/lead")),
        ] {
            let role = crate::state::Role {
                level,
                lead: lead.map(Into::into),
                domain: None,
                by: "x".into(),
                since: now,
            };
            s.roles.insert(id.into(), role);
        }
        let mut up = crate::spawn::tests::live_agent();
        up.since = now - chrono::Duration::minutes(10);
        up.state = crate::event::AgentState::Idle;
        s.agents.insert(A.into(), up);
        let spawn: crate::event::SpawnRequested = serde_json::from_value(serde_json::json!({
            "name": "a", "agent": A, "host": "h", "session": "s", "repo": "o/r",
            "branch": "b", "profile": "p", "brief": "", "why": "t"
        }))
        .unwrap();
        let actor = Actor {
            kind: ActorKind::Agent,
            id: "agent:h/s/lead".into(),
        };
        let asked = Envelope::new(actor, "p", Known::SpawnRequested(Box::new(spawn)));
        s.apply(&asked.into_event());
        let done = crate::event::TaskState::Completed;
        let task = crate::state::task_for_test("p", "t", done, Some(A.into()), now);
        s.tasks.insert("task:p/t".into(), task);

        let may = |s: &State, by: &str, card: Option<&str>, plain: bool| {
            super::by_agent_may(s, by, A, card, plain, now)
        };
        for by in ["agent:h/s/lead", "agent:h/s/top"] {
            assert!(may(&s, by, None, true).unwrap().is_some(), "{by}");
            let (why, next) = may(&s, by, None, false).unwrap_err();
            assert!(why.contains("--decide"), "{why}");
            assert!(!next.contains("ask retire"), "{next}");
        }
        for by in ["agent:h/s/peer", A, "agent:h/s/other"] {
            let (why, next) = may(&s, by, None, true).unwrap_err();
            assert!(why.contains("only with the person's yes"), "{by}: {why}");
            assert_eq!(next, "Ask its lead.", "{by}");
        }
        let (why, next) = may(&s, "agent:h/s/lead", Some("nope"), true).unwrap_err();
        assert!(why.contains("there is no card"), "{why}");
        assert!(!next.contains("ask retire"), "{next}");

        s.tasks.clear();
        let (why, next) = may(&s, "agent:h/s/lead", None, true).unwrap_err();
        assert!(why.contains("no task that ended"), "{why}");
        assert!(next.contains("ask the coordinator"), "{next}");
        assert!(!next.contains("leave it to the cleanup"), "{next}");
        let (_, next) = may(&s, "agent:h/s/root", None, true).unwrap_err();
        assert!(next.contains("ask retire"), "{next}");
        assert!(!next.contains("the cleanup takes"), "{next}");
        // #1390: a replaced agent is the host's to close: nobody is sent to the person for it.
        let mut replaced = s.clone();
        let old = replaced
            .spawns
            .values_mut()
            .find(|sp| sp.request.agent == A);
        old.unwrap().handoff = crate::handoff::Handoff::Replaced {
            by: "agent:h/s/a-2".into(),
            old_closed: false,
            name: Default::default(),
        };
        let next = replaced.agents.get(A).unwrap().clone();
        replaced.agents.insert("agent:h/s/a-2".into(), next);
        replaced.agents.get_mut(A).unwrap().state = crate::event::AgentState::Working;
        for by in ["agent:h/s/root", "agent:h/s/lead", "agent:h/s/other"] {
            let (why, next) = may(&replaced, by, None, true).unwrap_err();
            let said = format!("{why} {next}");
            assert!(said.contains("a-2 replaced it"), "{by}: {said}");
            assert!(
                said.contains("its host closes it by itself"),
                "{by}: {said}"
            );
            assert!(said.contains("it is working"), "{by}: {said}");
            assert!(!said.contains("ask retire"), "{by}: {said}");
            assert!(!said.contains("the person's yes"), "{by}: {said}");
        }
        // #3010: it gave its task up and nobody holds it: only a lead above it ends it.
        let mut gave = s.clone();
        let nobodys = crate::state::task_for_test("p", "t", done, None, now);
        gave.tasks.insert("task:p/t".into(), nobodys);
        let back = crate::state::GivenBack {
            by_lead: false,
            at: now,
        };
        let back = std::collections::BTreeMap::from([("task:p/t".to_string(), back)]);
        gave.given_back.insert(A.into(), back);
        assert!(may(&gave, "agent:h/s/lead", None, true).unwrap().is_some());
        for by in ["agent:h/s/other", "agent:h/s/peer"] {
            assert!(may(&gave, by, None, true).is_err(), "{by}");
        }
        assert_eq!(
            super::not_asked(&s, A),
            "it has worked since it was found at rest"
        );

        // A card lets anybody through, and the ask is no rule's.
        let ev = |id: &str, kind, by: &str, ty: &str, re: Option<&str>, data| {
            let body = serde_json::json!({ "type": ty, "data": data });
            let by = Actor {
                kind,
                id: by.into(),
            };
            let body: Known = serde_json::from_value(body).unwrap();
            let mut e = Envelope::new(by, "p", body).into_event();
            (e.id, e.re) = (id.into(), re.map(Into::into));
            e
        };
        let carded = State::fold(&[
            ev(
                "01",
                ActorKind::Host,
                "host:h",
                "agent.up",
                None,
                serde_json::json!({"agent": A, "host": "h", "state": "idle"}),
            ),
            ev(
                "02",
                ActorKind::Agent,
                "agent:h/s/lead",
                "ask.raised",
                None,
                serde_json::json!({"question": format!("Retire {A}?"), "options": ["yes", "no"]}),
            ),
            ev(
                "03",
                ActorKind::Human,
                "human:board",
                "ask.answered",
                Some("02"),
                serde_json::json!({"answer": "yes", "approve": false, "msg": "03m"}),
            ),
        ]);
        assert_eq!(may(&carded, "agent:h/s/peer", Some("02"), true), Ok(None));
    }

    /// #2674: an agent's `--decide=delete` is refused, a person's goes on to the retire.
    #[test]
    fn deleting_unsaved_work_is_a_persons_own() {
        use crate::retire::Decide;
        let agent = || Err("an agent ran it".to_string());
        let why = super::delete_is_a_persons(Some(Decide::Delete), agent).unwrap_err();
        assert!(why.to_string().contains("a person's own command"), "{why}");
        super::delete_is_a_persons(Some(Decide::Delete), || Ok(())).unwrap();
        for kept in [None, Some(Decide::Keep), Some(Decide::Stash)] {
            super::delete_is_a_persons(kept, agent).unwrap();
        }
    }

    use super::*;
    use crate::event::{Actor, Envelope, GiveupRequested, GiveupResult};

    #[tokio::test]
    async fn a_give_up_asked_of_another_host_waits_for_its_own_answer() {
        let mut s = crate::state::State::default();
        let asker = Actor {
            kind: ActorKind::Agent,
            id: "agent:a/s/lead".into(),
        };
        let asked = Known::GiveupRequested(GiveupRequested {
            host: "h".into(),
            path: "/w/a".into(),
        });
        let asked = Envelope::new(asker, "p", asked).into_event();
        let id = asked.id.clone();
        s.apply(&asked);
        let none = std::time::Duration::ZERO;
        let answer = |s: crate::state::State| {
            let id = id.clone();
            async move {
                let state = || std::future::ready(Ok(s.clone()));
                wait_giveup(state, &id, none, none).await.unwrap()
            }
        };
        assert_eq!(answer(s.clone()).await, None);
        let host = Actor {
            kind: ActorKind::Host,
            id: "host:h".into(),
        };
        let result = GiveupResult {
            ok: true,
            text: "retired".into(),
        };
        let mut e = Envelope::new(host, "p", Known::GiveupResult(result.clone())).into_event();
        e.re = Some(id.clone());
        s.apply(&e);
        assert_eq!(answer(s.clone()).await, Some(result.clone()));
        let reads = std::cell::Cell::new(0);
        let state = || {
            reads.set(reads.get() + 1);
            std::future::ready(match reads.get() {
                1 => Err(anyhow::anyhow!("no hub")),
                _ => Ok(s.clone()),
            })
        };
        let long = std::time::Duration::from_secs(60);
        let got = wait_giveup(state, &id, none, long).await.unwrap();
        assert_eq!(got, Some(result));
    }

    #[test]
    fn a_sweep_says_how_long_its_answer_can_take() {
        assert_eq!(
            waiting(&["a".into(), "b".into()]),
            "asked a, b; waiting for the sweep. It often takes about 10 minutes; after 20 this \
             command stops waiting and the sweep goes on."
        );
    }
}
