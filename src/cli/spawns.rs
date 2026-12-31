//! Starting agents: `spawn` (an agent on an issue or a titled task), `unqueue` (take a queued
//! spawn out) and `handoff` (hand an agent's work to a new agent).

use crate::*;

/// The shells `agent`'s pane runs besides the agent (#743): read from herdr and the process
/// table, so only on the agent's own host from inside its herdr session. ponytail: herdr only;
/// an orca or tmux pane reads as unknown until the CLI asks the host's own mux.
async fn handoff_shells(state: &State, agent: &str, me: &str) -> Result<Vec<String>, String> {
    let a = state.agents.get(agent).ok_or("it is not up")?;
    if a.host != me {
        return Err(format!("it runs on {}, not here", a.host));
    }
    let pane = a.pane.as_deref().ok_or("its pane is unknown")?;
    let session = agent.split('/').nth(1).unwrap_or_default();
    let sock = std::env::var_os("HERDR_SOCKET_PATH")
        .map(mux::Mux::herdr)
        .ok_or("this is no herdr pane: HERDR_SOCKET_PATH is unset")?;
    let here = agent_id::session_here(|k| std::env::var(k).ok()).ok_or("this is no herdr pane")?;
    if here != session {
        return Err(format!("it runs in herdr session {session}, not {here}"));
    }
    let info = mux::herdr_call(&sock, "pane.process_info", json!({ "pane_id": pane }))
        .await
        .map_err(|e| format!("{e:#}"))?;
    let shell = info["process_info"]["shell_pid"]
        .as_u64()
        .ok_or("herdr named no shell pid")?;
    Ok(spawn::background_shells(&scan::Procs::read(), shell as u32))
}

/// The tree `handoff --worktree`/`--fresh` asks for (#779); clap refuses both together.
fn handoff_tree_of(worktree: Option<&str>, fresh: bool) -> crate::handoff::Tree {
    match (worktree, fresh) {
        (Some(p), _) => crate::handoff::Tree::At(p.to_string()),
        (None, true) => crate::handoff::Tree::Fresh,
        (None, false) => crate::handoff::Tree::Recorded,
    }
}

/// Whether `state` shows `agent` as the owner of `task`.
fn holds(state: Option<&State>, task: &str, agent: &str) -> bool {
    state
        .and_then(|s| s.tasks.get(task))
        .is_some_and(|t| t.owner() == Some(agent))
}

/// The `task.state` that closed `task`, which a claim of it names.
fn finished_by(state: &State, task: &str) -> Option<String> {
    state.tasks.get(task)?.terminal().map(str::to_string)
}

/// Whether the waiting spawn CLI may still assign `task` for a host older than #376. A finished
/// task is not unowned work: assigning it would be an unintended reclaim.
fn spawn_fallback_may_assign(state: Option<&State>, task: &str) -> bool {
    state.is_some_and(|s| {
        s.tasks
            .get(task)
            .is_none_or(|t| !t.state().is_terminal() && t.owner().is_none())
    })
}

/// `repo sample [owner/repo]` (#1902): the spawn that has one of the person's agents write or
/// improve the repository's scripts, after saying what it starts. `None`: nothing to start.
pub(crate) async fn sample_agent(
    ctx: &Ctx,
    repo: Option<String>,
    profile: Option<String>,
    yes: bool,
) -> Result<Option<Cmd>> {
    let repo = match repo {
        Some(r) => r,
        None => {
            let cwd = std::env::current_dir()?;
            scan::repo_of(&cwd.to_string_lossy())
                .await
                .and_then(|top| crate::fleet_config::slug_of(std::path::Path::new(&top)))
                .context("not in a checkout with an origin remote: name the repository")?
        }
    };
    let name = crate::repo_scripts::sample_name(&repo);
    let (cfg, _) = crate::fleet_config::find_for(&ctx.cli.instance, &repo)?;
    let (state, note) = caps_state(ctx).await?;
    if let Some(n) = note {
        eprintln!("agent-fleet: {n}");
    }
    if let Some(agent) = crate::repo_scripts::sample_open(&state, &repo, Utc::now()) {
        println!("{agent} is already on {repo}'s scripts");
        return Ok(None);
    }
    let issue = crate::brief::Issue {
        repo: repo.clone(),
        title: "fleet scripts".into(),
        labels: Vec::new(),
    };
    let overrides = spawn::Overrides {
        profile: profile.as_deref(),
        host: None,
        level: None,
        reason: profile.is_some().then_some("the person named it"),
        ..Default::default()
    };
    let d = spawn::decide(&cfg, &issue, &overrides, &state, &ctx.host_name())?;
    // Another host prepares the worktree by its own fleet.toml.
    let checkout = crate::fleet_config::machine_dir(&ctx.cli.instance)
        .filter(|_| d.host == ctx.host_name())
        .and_then(|m| crate::fleet_config::registered(&m).ok()?.remove(&repo));
    let ready = match &checkout {
        Some(at) => {
            crate::repo_scripts::check(at, Some(&cfg), crate::repo_scripts::Script::Ready).await
        }
        None => crate::repo_scripts::Found::Unknown,
    };
    let whom = format!(
        "{} (profile {}) on {}",
        cfg.profiles[&d.profile].kind, d.profile, d.host
    );
    println!("{}", sample_says(&repo, &whom, &ready));
    if !yes {
        use std::io::{IsTerminal, Write};
        if !std::io::stdin().is_terminal() {
            bail!("not a terminal to ask in: pass --yes to start it");
        }
        print!("Start it? [y/N] ");
        std::io::stdout().flush()?;
        let mut said = String::new();
        std::io::stdin().read_line(&mut said)?;
        if !matches!(said.trim(), "y" | "Y" | "yes") {
            return Ok(None);
        }
    }
    // One file for a repository, written anew each time.
    let brief = ctx.paths.dir.join(format!("{name}.md"));
    std::fs::create_dir_all(&ctx.paths.dir)?;
    let me = ctx.me().await?.id;
    std::fs::write(&brief, sample_brief(&repo, &me))
        .with_context(|| format!("write {}", brief.display()))?;
    let brief = brief.to_string_lossy().into_owned();
    Ok(Some(sample_spawn(
        &repo, &name, &brief, &d.profile, &d.host,
    )?))
}

/// What `repo sample` says before its yes: the agent is an ordinary one, so what it is asked to
/// leave alone is only asked, and a spawn runs the repository's own `ready` (#2895).
fn sample_says(repo: &str, whom: &str, ready: &crate::repo_scripts::Found) -> String {
    let first = match ready {
        crate::repo_scripts::Found::Uses(command) => {
            format!("the fleet first runs this repository's own `{command}`")
        }
        _ => "the fleet first runs this repository's own command to prepare one, if it finds one"
            .to_string(),
    };
    format!(
        "This starts an agent on {repo}: {whom}. It works in a new worktree, where {first}. It is \
         asked to look first: change nothing, run none of the repository's commands, report and \
         propose. Then it builds only what you accept, in a draft pull request. It is only asked: \
         nothing holds it to that."
    )
}

/// The brief that goes to the agent: the one in the binary, for `repo`, reporting to `lead`. A
/// result left on the agent's own screen reaches nobody.
fn sample_brief(repo: &str, lead: &str) -> String {
    format!(
        "Repository: {repo}\n\n{}\nSend your report and proposals:\n`agent-fleet tell {lead} ASK {repo} \
         \"<the owner's yes is needed: report, then numbered proposals>\"`\nWhen you are done, send \
         the result (the pull request's link, or in one line why there is none):\n`agent-fleet tell {lead} DONE {repo} \"<result>\"`\n",
        crate::repo_scripts::BRIEF
    )
}

/// The `spawn` that `repo sample` runs.
/// `profile` and `host` are what the person agreed to: the spawn decides neither again.
fn sample_spawn(repo: &str, name: &str, brief: &str, profile: &str, host: &str) -> Result<Cmd> {
    // `--no-queue`: a queued retry would run `repo sample` again, not the spawn.
    let args = [
        "agent-fleet",
        "spawn",
        repo,
        "--title",
        "fleet scripts",
        "--name",
        name,
        "--brief",
        brief,
        "--profile",
        profile,
        "--host",
        host,
        "--reason",
        "what the person agreed to",
        "--no-queue",
    ];
    Ok(Cli::try_parse_from(args)?.cmd)
}

/// The `spawn.requested` of a spawn; `queued` is the entry it retries, its `re`.
fn spawn_request(
    me: Actor,
    project: &str,
    req: SpawnRequested,
    queued: Option<&str>,
) -> Envelope<Known> {
    let request = Envelope::new(me, project, Known::SpawnRequested(Box::new(req)));
    match queued {
        Some(q) => request.re(q),
        None => request,
    }
}

/// A spawn a goal's stage holds (#3035). The retry of a queued one keeps its entry waiting,
/// with why, as one that waits for a multiplexer does.
fn held(retry: bool, why: String) -> Result<()> {
    if retry {
        eprintln!("{why}");
        std::process::exit(queued::EXIT_CANNOT_START);
    }
    bail!(why)
}

/// Sends a spawn's request. A goal's stage can refuse the one of a goal's lead (#3035), so that
/// one is sent or refused at once: a refused line of the spool makes a host fold its whole log
/// again.
pub(crate) async fn send_request(
    ctx: &Ctx,
    state: &State,
    request: Envelope<Known>,
) -> Result<String> {
    if !state.leads_staged_goal(&request.actor.id) {
        return ctx.write(request).await;
    }
    ctx.client()?.write_exclusive(&request).await?;
    println!("spawn.requested {}", request.id);
    Ok(request.id)
}

/// What `unqueue` says once its drop is written, by what the entry did.
fn unqueue_report(s: &State, id: &str, target: &str) -> Result<String> {
    match s.queued.get(id).map(|q| &q.phase) {
        Some(crate::queued::Phase::Left {
            outcome: Unqueued::Dropped,
            ..
        }) => Ok(format!("dropped queued spawn of {target}")),
        Some(crate::queued::Phase::Left { outcome, .. }) => {
            bail!("not dropped: {id} already left the queue: {outcome:?}")
        }
        _ => bail!("the drop of {id} is written but not confirmed yet: see `agent-fleet ps`"),
    }
}

/// The PR `--reviews` names.
fn reviewed_pr(target: &str) -> Result<(String, u64)> {
    match spawn::parse_pr_target(target)? {
        (slug, Some(pr)) => Ok((slug, pr)),
        _ => bail!("--reviews takes <owner/repo>#<pr>, not {target}"),
    }
}

/// Why `by` cannot start `agent` as the reviewer of the PR, checked before the spawn is written
/// (#1268); `None` when it can.
fn review_spawn_refused(s: &State, slug: &str, pr: u64, agent: &str, by: &str) -> Option<String> {
    if !s.lead_or_root(by) {
        return Some(format!(
            "{by} is no lead or root; ask your lead or the root to run this spawn"
        ));
    }
    if s.pr_ended(&State::verdict_key(slug, pr)) {
        return Some("the PR is merged or closed".into());
    }
    s.open_pr(slug, pr)
        .and_then(|o| crate::pr_lifecycle::naming_refused(o, agent, by))
        .map(|why| format!("{why}; start another agent with --name"))
}

/// Refuses a reviewer in another repository than the PR's where the host can start it in the PR's
/// own, with the command that does (#2882): a tree of a repository it does not review is no use to
/// it, and no hook of that repository can judge it. `said`: a retry does not say again why it goes on.
fn review_belongs_here(
    ctx: &Ctx,
    s: &State,
    at: (&str, Option<&str>),
    asked: (&str, &str, &crate::fleet_config::Profile),
    (slug, pr): (&str, u64),
    said: bool,
) -> Result<()> {
    use crate::review::Belongs;
    let (on, typed) = at;
    let machine = crate::fleet_config::machine_dir(&ctx.cli.instance);
    let checkouts =
        crate::fleet_config::served(&ctx.paths.dir, machine.as_deref()).unwrap_or_default();
    match crate::review::belongs(s, on, asked, slug, &checkouts, machine.as_deref()) {
        Belongs::Here => {}
        Belongs::HereSince(why) if !said => eprintln!(
            "agent-fleet: the reviewer of {slug}#{pr} gets a tree of {}, though {on} serves {slug}: {why}",
            asked.0
        ),
        Belongs::HereSince(_) => {}
        Belongs::ThePrs(own) => {
            let host = typed.map(|h| format!(" --host {h}")).unwrap_or_default();
            bail!(
                "--reviews {slug}#{pr} refused: {on} serves {own}, and a reviewer's tree belongs to the repository it reviews; run `agent-fleet spawn {own} --reviews {own}#{pr}{host}` and add your other flags"
            );
        }
    }
    Ok(())
}

/// Why the retry of a queued `--reviews` spawn starts nobody: somebody has reviewed the PR's
/// newest READY since, or still does (#2830). One line: the queue tells its last.
fn review_not_needed(s: &State, slug: &str, pr: u64, now: chrono::DateTime<Utc>) -> Option<String> {
    use crate::state::ReviewTaken;
    let (sha, taken) = s.review_taken(slug, pr, now)?;
    let at = sha.get(..8).unwrap_or(&sha);
    Some(match taken {
        ReviewTaken::Reading(who) => {
            let verb = if who.len() == 1 { "reviews" } else { "review" };
            let who = who.join(" and ");
            format!("not started: {who} already {verb} {slug}#{pr} at {at}")
        }
        ReviewTaken::Reviewed(who) => {
            let who = who.join(" and ");
            format!("not started: {slug}#{pr} is already reviewed at {at} by {who}")
        }
    })
}

/// Who a `--reviews` spawn is written as. It names the PR's reviewer, so in a herdr pane it is the
/// pane's own agent, as for `agent-fleet reviewer` (#1268). The host's retry of a queued spawn is
/// written as its requester instead, whatever pane the host runs in: that requester was pinned
/// when the spawn was queued, and the retry must be exactly the entry's command.
async fn reviews_writer(ctx: &Ctx, state: &State, queued: Option<&str>) -> Result<Actor> {
    let Some(id) = queued else {
        return ctx.pane_pinned_me().await;
    };
    let given: Vec<String> = std::env::args().skip(1).collect();
    match state.queued.get(id) {
        Some(q) if q.phase.open() && queued::retry_args(id, q) == given => ctx.me().await,
        _ => bail!("--queued {id} is not the retry of a queued --reviews spawn"),
    }
}

/// The agent name a spawn without `--name` gets.
///
/// A domain lead is named for its job, the title's words: no profile prefix and no issue number,
/// both of which change while the job stays (#1356).
fn default_name(
    level: Level,
    prefix: &str,
    issue: Option<u64>,
    reviews: Option<&(String, u64)>,
    title: &str,
) -> String {
    if level == Level::DomainLead {
        return crate::brief::title_slug(title, 32);
    }
    match (issue, reviews) {
        (Some(n), _) => format!("{prefix}{n}"),
        (None, Some((_, pr))) => format!("{prefix}rv{pr}"),
        // herdr caps an agent name at 32 characters.
        (None, None) => format!(
            "{prefix}{}",
            crate::brief::title_slug(title, 32usize.saturating_sub(prefix.len()))
        ),
    }
}

/// What a reviewer started with `--reviews` is told after the ordinary brief, which is written
/// for an implementer.
fn review_brief(slug: &str, pr: u64) -> String {
    format!(
        "## You review {slug}#{pr}\n\n\
         You are the named reviewer of this pull request, at its head and every later one. This \
         section goes before anything above that says to change code.\n\n\
         - Read the diff at the PR's head. Change, commit, push and merge nothing.\n\
         - Post your findings as a comment on the PR.\n\
         - `agent-fleet review-posted {slug}#{pr} <full head sha> <number of findings>`\n\
         - `agent-fleet verdict {slug}#{pr} READY|CHANGES <full head sha>`\n\
         - After CHANGES, review the next head the same way.\n"
    )
}

/// The state a spawn checks caps, quotas and "already up" against. With none it is refused: an
/// empty fleet passes every one of them.
pub(crate) async fn caps_state(ctx: &Ctx) -> Result<(State, Option<String>)> {
    ctx.snapshot_state().await.context(
        "spawn refused: no state of the fleet, so caps, quotas and agents already up cannot be checked; run it again when the hub answers",
    )
}

pub(crate) async fn spawn(ctx: &Ctx) -> Result<()> {
    let Cmd::Spawn {
        target,
        title,
        reviews,
        scope,
        name,
        branch,
        in_place,
        brief: brief_file,
        profile,
        host,
        level,
        role,
        estimate,
        reason,
        expect,
        kind,
        set,
        dry_run,
        goal,
        no_goal,
        no_wait,
        mcp,
        no_queue,
        queued,
    } = &ctx.cli.cmd
    else {
        unreachable!()
    };
    let (repo, issue_n) = spawn::parse_target(target)?;
    let reviews = reviews.as_deref().map(reviewed_pr).transpose()?;
    if let Some((slug, pr)) = &reviews
        && issue_n.is_some()
    {
        bail!(
            "--reviews {slug}#{pr} takes a target with no issue: `agent-fleet spawn {repo} --reviews {slug}#{pr}`"
        );
    }
    // A reviewer needs no --title: the PR says what the work is.
    let title = &title.clone().or_else(|| {
        reviews
            .as_ref()
            .map(|(slug, pr)| format!("review {slug}#{pr}"))
    });
    let issue = match (issue_n, title) {
        (Some(_), Some(_)) => bail!("--title is for a target with no issue"),
        (Some(n), None) => crate::brief::gh_issue(&repo, n).await?,
        (None, Some(t)) => crate::brief::Issue {
            repo: repo.clone(),
            title: t.clone(),
            labels: Vec::new(),
        },
        (None, None) => bail!("{repo} names no issue: say what the work is with --title"),
    };
    if let Some((slug, _)) = &reviews {
        crate::forge::require_pulls(slug)?;
    }
    let (mut cfg, cfg_dir) = crate::fleet_config::find_for(&ctx.cli.instance, &repo)?;
    if reviews.is_some() {
        // A reviewer drains the review backlog, so the backlog never holds one (#565).
        cfg.review.max_waiting = None;
    }
    let (state, note) = caps_state(ctx).await?;
    if let Some(n) = note {
        eprintln!("agent-fleet: {n}");
    }
    // #2823: where a role has its model, another one is taken with a reason.
    if cfg.classes.is_empty() && role.is_some() {
        eprintln!("agent-fleet: fleet.toml has no [classes], so --role changes nothing");
    }
    // What the program runs again by itself needs none.
    let mut unreasoned = None;
    if reason.is_none() && queued.is_none() {
        if estimate.is_some() {
            bail!("--estimate is a judgement: say why with --reason \"<why>\"");
        }
        if !cfg.classes.is_empty() && profile.is_some() {
            let on = crate::writers::WRITERS_ON;
            let agents = on && crate::cli::onboard::an_agents(ctx).await?;
            unreasoned = Some(profile_without_reason(on, agents)?);
        }
    }
    let profile = profile
        .as_deref()
        .or_else(|| reviews.as_ref().and_then(|_| cfg.default_reviewer()));
    if reviews.is_some()
        && let Some(p) = profile
        && !cfg.profiles.contains_key(p)
    {
        bail!(
            "fleet.toml has no profile `{p}` to start the reviewer with; name one with --profile"
        );
    }
    let me = match &reviews {
        Some(_) => Ok(reviews_writer(ctx, &state, queued.as_deref()).await?),
        None => ctx.me().await,
    };
    // Only the retry asks: a lead that types a second `--reviews` spawn wants a second reviewer.
    if queued.is_some()
        && let Some((slug, pr)) = &reviews
        && let Some(why) = review_not_needed(&state, slug, *pr, Utc::now())
    {
        eprintln!("{why}");
        std::process::exit(queued::EXIT_NOT_NEEDED);
    }
    let overrides = spawn::Overrides {
        profile,
        host: host.as_deref(),
        level: *level,
        role: *role,
        estimate: *estimate,
        reason: reason.as_deref().or(unreasoned),
        reviews: reviews.is_some(),
    };
    // The work's goal.
    let work_goal = (goal.as_deref().map(super::goals::goal_id))
        // A caller with no name has no goal to pass on; the spawn says so further down.
        .or_else(|| {
            me.as_ref()
                .ok()
                .filter(|_| !*no_goal)
                .and_then(|a| super::goals::inherited(&state, &a.id))
        });
    let decided = spawn::decide(&cfg, &issue, &overrides, &state, &ctx.host_name());
    // Before anything is written, a queue entry included: a review that would not count starts no
    // agent (#1268). Over the limits there is no decision yet, so the one an empty fleet would get
    // stands in for it.
    let unlimited = match &decided {
        Err(e) if waits_for_room(e) => spawn::decide(
            &cfg,
            &issue,
            &overrides,
            &State::default(),
            &ctx.host_name(),
        )
        .ok(),
        _ => None,
    };
    if let Some(d) = decided.as_ref().ok().or(unlimited.as_ref()) {
        // A goal whose stage holds new work (#3035) starts nobody, but its own lead, and a lead
        // with nothing but such a goal starts nobody at all: asked before the first write, the
        // queue's too.
        if let Ok(me) = &me
            && let Some(why) = state.refuses_start_by(&me.id)
        {
            held(queued.is_some(), why)?;
        }
        if let Some(g) = &work_goal {
            let name = name.clone().unwrap_or_else(|| {
                let prefix = &cfg.profiles[&d.profile].prefix;
                default_name(d.level, prefix, issue_n, reviews.as_ref(), &issue.title)
            });
            let task = match issue_n {
                Some(n) => crate::state::task_id(&repo, n),
                None => crate::brief::title_task_id(&repo, &name),
            };
            let agent = format!("agent:{}/{}/{name}", d.host, cfg.session);
            let leads = matches!(d.level, Level::DomainLead | Level::ImplementationLead);
            if let Some(why) =
                state.refuses_holding(g, &task, leads.then_some(agent.as_str()), leads)
            {
                held(queued.is_some(), why)?;
            }
        }
        if let (Some((slug, pr)), Ok(me)) = (&reviews, &me) {
            let prefix = &cfg.profiles[&d.profile].prefix;
            let name = name.clone().unwrap_or_else(|| {
                default_name(d.level, prefix, issue_n, reviews.as_ref(), &issue.title)
            });
            let agent = format!("agent:{}/{}/{name}", d.host, cfg.session);
            if let Some(why) = review_spawn_refused(&state, slug, *pr, &agent, &me.id) {
                bail!("--reviews {slug}#{pr} refused: {why}");
            }
            review_belongs_here(
                ctx,
                &state,
                (&d.host, host.as_deref()),
                (&repo, &d.profile, &cfg.profiles[&d.profile]),
                (slug, *pr),
                queued.is_some(),
            )?;
        } else if issue_n.is_none()
            && let Some(why) =
                crate::fleet_config::uncounted_review(&repo, &issue.title, &d.profile)
        {
            bail!("{why}");
        }
    }
    let d = match decided {
        Ok(d) => d,
        // Queued already, and only this entry waits: for a multiplexer, or for a seat of its class.
        Err(e) if queued.is_some() && waits_alone(&e) => {
            eprintln!("{e:#}");
            std::process::exit(queued::EXIT_CANNOT_START);
        }
        Err(e) if waits_for_room(&e) && !*dry_run => {
            if *no_queue {
                eprintln!("agent-fleet: {e:#}");
                std::process::exit(queued::EXIT_OVER_LIMITS);
            }
            // Kept, not lost (#374): this host retries it until the limits allow.
            let me = me.map_err(|m| anyhow::anyhow!("{e:#}; not queued: {m:#}"))?;
            let target_ref = match issue_n {
                Some(n) => format!("{repo}#{n}"),
                None => repo.clone(),
            };
            let args = queued::kept_args(
                std::env::args().skip(1),
                &ctx.cli.instance,
                &ctx.cli.project,
            );
            match queued::admit(
                &state,
                &ctx.host_name(),
                &target_ref,
                &args,
                issue_n.is_some(),
                Utc::now(),
            ) {
                Err(why) => bail!("{e:#}; not queued: {why}"),
                Ok(Some(id)) => {
                    println!(
                        "already queued {target_ref} ({id}): {e:#}; `agent-fleet unqueue {id}` drops it"
                    );
                    return Ok(());
                }
                Ok(None) => {}
            }
            let dir = std::env::current_dir()?.display().to_string();
            let reason = format!("{e:#}");
            let body = Known::SpawnQueued(SpawnQueued {
                target: target_ref.clone(),
                args,
                host: ctx.host_name(),
                dir,
                reason: reason.clone(),
            });
            let id = ctx
                .write(Envelope::new(me, state::task_project(&repo), body))
                .await?;
            let place = ctx
                .client()?
                .state()
                .await
                .ok()
                .and_then(|s| queued::place(&s, &id, chrono::Utc::now()))
                .map_or_else(String::new, |p| format!(", place {p}"));
            println!(
                "queued {target_ref} ({id}{place}): {reason}; {} retries it for up to 2 h (`agent-fleet unqueue {id}` drops it)",
                ctx.host_name()
            );
            return Ok(());
        }
        Err(e) => return Err(e),
    };
    let prof = &cfg.profiles[&d.profile];
    spawn::check_mcp_kind(&d.profile, &prof.kind, mcp)?;
    // A lead writes no code — it reads, routes and merges — so it runs in the host's
    // own checkout of the repo: --in-place asks for that outright, and --branch (which
    // conflicts with it) is a lead's opt-out back to a worktree.
    let in_place_flag = *in_place;
    let in_place = spawn::in_place(in_place_flag, branch, d.level);
    let name = name.clone().unwrap_or_else(|| {
        default_name(
            d.level,
            &prof.prefix,
            issue_n,
            reviews.as_ref(),
            &issue.title,
        )
    });
    if let Some(why) = crate::state::name_problem(&name) {
        bail!("{why}");
    }
    // A reviewer that --reviews names counts, so the warning is not for it.
    let handmade_review = reviews
        .is_none()
        .then(|| crate::fleet_config::handmade_review_note(&cfg, &name, &issue.title, &d.profile))
        .flatten();
    let branch_given = branch.is_some();
    let branch = branch.clone().unwrap_or_else(|| name.clone());
    let agent = format!("agent:{}/{}/{name}", d.host, cfg.session);
    if state.agents.contains_key(&agent) {
        bail!("{agent} is already up");
    }
    let now = Utc::now();
    if state
        .spawns
        .values()
        .any(|s| s.request.agent == agent && state.spawn_pending(s, now))
    {
        bail!("a spawn for {agent} is already pending");
    }
    let lead = match &me {
        Ok(a) => a.id.clone(),
        Err(_) if *dry_run => "?".into(),
        Err(e) => return Err(anyhow::anyhow!("{e:#}")),
    };
    let task = match issue_n {
        Some(n) => crate::state::task_id(&repo, n),
        None => crate::brief::title_task_id(&repo, &name),
    };
    let target_ref = match issue_n {
        Some(n) => format!("{repo}#{n}"),
        None => repo.clone(),
    };
    let mut vals = cfg.vars.clone();
    for (k, v) in set {
        vals.insert(k.clone(), v.clone());
    }
    for (k, v) in [
        ("NAME", name.as_str()),
        ("KIND", d.profile.as_str()),
        ("PROGRAM", prof.kind.as_str()),
        ("SLUG", repo.as_str()),
        ("ISSUE", &issue_n.map_or(String::new(), |n| n.to_string())),
        ("REF", target_ref.as_str()),
        ("TASK", task.as_str()),
        ("TITLE", issue.title.as_str()),
        ("BRANCH", branch.as_str()),
        ("SCOPE", scope.as_deref().unwrap_or("")),
        ("HOST", d.host.as_str()),
        ("LEVEL", &d.level.to_string()),
        ("LEAD", &crate::handoff::lead_name(&state, &lead)),
        ("HANDOFF", ""),
    ] {
        vals.insert(k.into(), v.to_string());
    }
    let src = std::fs::read_to_string(cfg_dir.join(&cfg.brief))
        .with_context(|| format!("read {}", cfg_dir.join(&cfg.brief).display()))?;
    let src = crate::shipped::in_force(&cfg_dir.join(&cfg.brief), src);
    let brief = crate::brief::render(crate::brief::brief_body(&src), &vals)?;
    let machine = crate::fleet_config::machine_dir(&ctx.cli.instance)
        .context("no user config dir; set AGENT_FLEET_CONFIG_DIR")?;
    let brief = match &reviews {
        Some((slug, pr)) => format!("{brief}\n{}", review_brief(slug, *pr)),
        None => brief,
    };
    let brief = match brief_file {
        Some(f) => {
            std::fs::read_to_string(f).with_context(|| format!("read brief {}", f.display()))?
        }
        None => setup::brief_for(d.level, brief, &machine)?,
    };
    // The role's text, the operator's rules and the repository's addition (#2823).
    let checkout = crate::fleet_config::registered(&machine)?.remove(&repo);
    let brief = crate::roles::with_role(
        brief,
        d.level,
        crate::roles::standing(&state, &repo, &agent),
        Some(&machine),
        checkout.as_deref(),
    )?;
    // Said after a brief of the spawner's own too: it may not know.
    let brief = match crate::forge::to_ask(&repo) {
        crate::forge::Forge::None if d.level != Level::RootCoordinator => {
            format!("{brief}\n\n{}", crate::brief::no_forge(d.level, &branch))
        }
        _ => match crate::forge::remote_of(&repo) {
            Some(server) => format!("{brief}\n\n{}", crate::brief::server(&repo, &server)),
            None => brief,
        },
    };
    if brief.trim().is_empty() {
        bail!("the brief is empty");
    }
    // What the spawner wrote itself: the scope, or a whole brief file (#1750).
    let written = brief_file
        .as_ref()
        .map_or_else(|| scope.as_deref().unwrap_or(""), |_| brief.as_str());
    if d.level == Level::Implementer && sends_to_the_operator(written) {
        eprintln!(
            "agent-fleet: warning: your brief tells {name} to ask the operator; an implementer's question goes to its lead. Write \"bring it to me\""
        );
    }
    // Shown where the decision is made (#2198); a spawn goes on without it.
    let advice = super::assess::at_spawn(ctx, &repo, &issue.title, issue_n).await;
    // Who may not take the task off its goal hears it before anything is started.
    if *no_goal
        && state.tasks.contains_key(&task)
        && let Ok(a) = me.as_ref()
    {
        super::goals::hung(&state, a, &task)?;
    }
    let brief = match &work_goal {
        Some(g) => {
            let lead = matches!(d.level, Level::DomainLead | Level::ImplementationLead);
            super::goals::brief_head(&state, g, lead)? + &brief
        }
        None => brief,
    };
    if *dry_run {
        println!("spawn {target_ref} \"{}\"", issue.title);
        println!("rule      {}", d.why);
        println!("config    {}", cfg_dir.join("fleet.toml").display());
        println!("profile   {} (kind {})", d.profile, prof.kind);
        println!("host      {}", d.host);
        println!("session   {}", cfg.session);
        println!("name      {name}");
        let place = if in_place_flag {
            "the host's own checkout (--in-place)".to_string()
        } else if in_place {
            format!("the host's own checkout (a {} writes no code)", d.level)
        } else if branch_given {
            format!("a worktree on {branch} (--branch)")
        } else {
            format!("a worktree on {branch}")
        };
        println!("place     {place}");
        println!("level     {}", d.level);
        println!("lead      {lead}");
        println!("task      {task}");
        if let Some(a) = &advice {
            print!("{}", crate::assess::render_spawn(a, expect.is_some()));
        }
        if let Some((slug, pr)) = &reviews {
            println!("review    named the reviewer of {slug}#{pr}");
        }
        if let Some(note) = &handmade_review {
            println!("review    {note}");
        }
        println!("--- brief ---");
        print!("{brief}");
        return Ok(());
    }
    let events = match expect {
        Some(_) => Vec::new(),
        None => ctx.events().await?,
    };
    if let Some(a) = &advice {
        print!("{}", crate::assess::render_spawn(a, expect.is_some()));
    }
    let expect = slow::resolve(
        &events,
        Utc::now(),
        &d.profile,
        expect.map(|s| s as u64),
        &cfg.slow,
    );
    println!(
        "spawn {target_ref} → {} ({}) on {} as {name} · {}",
        d.profile, prof.kind, d.host, d.why
    );
    if let Some(why) = crate::spawn::session_refused(&state, &d.host, &cfg.session) {
        bail!(why);
    }
    let me = me.map_err(|e| anyhow::anyhow!("{e:#}"))?;
    // A queue retry that runs twice (its claim went stale with the hub unreachable)
    // repeats the task writes below; only the first request counts.
    if !state.tasks.contains_key(&task) {
        let created = Envelope::new(
            me.clone(),
            state::task_project(&repo),
            Known::TaskCreated(TaskCreated {
                title: issue.title.clone(),
                url: issue_n.map(|n| format!("https://github.com/{repo}/issues/{n}")),
            }),
        );
        ctx.client()?.write_exclusive(&created.task(&task)).await?;
    }
    // What the waiting CLI may still need to assign with (a host older than #376).
    let assign = Envelope::new(
        me.clone(),
        state::task_project(&repo),
        Known::TaskAssigned(TaskAssigned {
            expect: Some(expect),
            agent: agent.clone(),
            lead: Some(lead.clone()),
        }),
    )
    .task(&task);
    let agent_id = agent.clone();
    // At every spawn, so that no later change of a level or of a project's lead moves a count.
    let by_level = crate::fleet_config::Role::of(d.level, reviews.is_some());
    let (recorded_class, recorded_estimate, recorded_role) = spawn::recorded(
        d.class,
        *estimate,
        Some(role.unwrap_or(by_level)),
        crate::writers::WRITERS_ON,
    );
    let req = SpawnRequested {
        class: recorded_class,
        estimate: recorded_estimate,
        role: recorded_role,
        name,
        agent,
        host: d.host.clone(),
        session: cfg.session.clone(),
        repo: repo.clone(),
        issue: issue_n,
        branch,
        profile: d.profile.clone(),
        brief,
        level: Some(d.level),
        // The root coordinator reports to nobody, also when a person's shell started it.
        lead: (d.level != Level::RootCoordinator).then_some(lead),
        worktree: None,
        replaces: None,
        handoff: None,
        takes_name: None,
        in_place,
        expect: Some(expect),
        mcp: mcp.clone(),
        why: d.why.clone(),
    };
    // An earlier run of this name may have left its task finished; this one opens it again.
    let reopens = issue_n
        .is_none()
        .then(|| finished_by(&state, &task))
        .flatten();
    let request = spawn_request(me.clone(), &ctx.cli.project, req, queued.as_deref());
    let id = send_request(ctx, &state, request).await?;
    // A kind that was given is kept also when the advice did not come in time: the kind alone.
    let assessed = match &advice {
        Some(a) => Some(a.kept(kind.clone())),
        None => kind.clone().map(|kind| event::TaskAssessed {
            kind: Some(kind),
            ..Default::default()
        }),
    };
    if let Some(assessed) = assessed {
        let body = Known::TaskAssessed(assessed);
        let kept = Envelope::new(me.clone(), state::task_project(&repo), body).task(&task);
        // The spawn is asked for: a note that cannot be kept does not fail it.
        if let Err(e) = async { ctx.client()?.write(&kept).await }.await {
            eprintln!("warning: the advice for {task} is not kept: {e:#}");
        }
    }
    if let Some(note) = &handmade_review {
        eprintln!("warning: {note}");
    }
    // Named once the agent is up, so a failed spawn replaces no earlier naming; with --no-wait
    // there is no later moment to do it. Where nobody is named, already while it starts.
    if let (Some((slug, pr)), false) = (&reviews, *no_wait) {
        super::merges::name_the_starting(ctx, me.clone(), slug, *pr, &agent_id).await;
    }
    let waited = if *no_wait {
        Ok(())
    } else {
        spawn::wait_result(&ctx.client()?, &id).await
    };
    if let (Some((slug, pr)), Ok(())) = (&reviews, &waited)
        && let Err(e) =
            super::merges::write_naming(ctx, me.clone(), slug, *pr, agent_id.clone()).await
    {
        eprintln!(
            "warning: {agent_id} is not named the reviewer of {slug}#{pr}, so its verdict will not count: {e:#}; run `agent-fleet reviewer {slug}#{pr} {agent_id}`"
        );
    }
    // Queued, failed or not waited for: the goal is not set, and nothing else would say so.
    if (*no_wait || waited.is_err())
        && let Some(g) = &work_goal
    {
        eprintln!(
            "agent-fleet: {g} is not set on {task}; once {agent_id} is up: \
             `agent-fleet task add {task} --to {agent_id} --goal {g}`"
        );
    }
    waited?;
    if *no_goal {
        // A task the spawn has yet to make hangs on none.
        match super::goals::take_off(ctx, &me, &task).await {
            Ok(Some(g)) => println!("{task} is off {g}"),
            Ok(None) => {}
            Err(e) => eprintln!("warning: {task} is not taken off its goal: {e:#}"),
        }
    }
    // The host assigns the task on an ok `spawn.result`, issue or not (#376).
    if !no_wait {
        // The host only logs a failed assignment: say it here, where someone reads it.
        // An unowned open task is assigned here, for a host older than #376; a 409 then
        // means the host did it after all.
        let state = match ctx.client()?.state().await {
            Ok(s) => Some(s),
            Err(e) => {
                eprintln!(
                    "warning: {task} is not confirmed assigned to {agent_id}: the hub's state could not be read: {e:#}"
                );
                None
            }
        };
        let owner = state.as_ref().and_then(|s| {
            s.tasks
                .get(&task)
                .and_then(|t| t.owner().map(str::to_string))
        });
        let may_assign = spawn_fallback_may_assign(state.as_ref(), &task);
        // Still closed as it was before the request: not one this agent has finished since.
        let reopens = reopens
            .filter(|t| state.as_ref().and_then(|s| finished_by(s, &task)).as_ref() == Some(t));
        match owner.as_deref() {
            _ if reopens.is_some() => {
                let claim = assign.clone().re(reopens.unwrap_or_default());
                match ctx.client()?.write_exclusive(&claim).await {
                    Ok(_) => println!("task.assigned {task} (opened again)"),
                    Err(e) => eprintln!("warning: {task} is not assigned to {agent_id}: {e:#}"),
                }
            }
            Some(o) if o == agent_id => {}
            None if may_assign => match ctx.client()?.write_exclusive(&assign).await {
                Ok(_) => println!("task.assigned {task}"),
                // A 409 is the host's own assignment landing first, a one-PR refusal, or a race
                // with a finish: the hub's reason says which.
                Err(e)
                    if e.downcast_ref::<client::Refused>()
                        .is_some_and(|r| r.status == reqwest::StatusCode::CONFLICT) =>
                {
                    // The host's own assignment landing first is not a refusal (#1030).
                    let fresh = ctx.client()?.state().await.ok();
                    if !holds(fresh.as_ref(), &task, &agent_id) {
                        eprintln!(
                            "warning: {task} is not assigned to {agent_id}: the hub refused (409): {e:#}"
                        )
                    }
                }
                Err(e) => eprintln!("warning: {task} is not assigned to {agent_id}: {e:#}"),
            },
            // A failed state read already warned above.
            None if state.is_none() => {}
            None => eprintln!(
                "warning: {task} is not assigned to {agent_id}: the hub did not prove it open and unowned"
            ),
            Some(o) => eprintln!(
                "warning: {task} is not assigned to {agent_id}: {o} holds it; the host's log says why"
            ),
        }
    }
    // Not over a goal the task has, unless one was named.
    if !no_wait && let Some(g) = &work_goal {
        let has_one = ctx
            .client()?
            .state()
            .await?
            .tasks
            .get(&task)
            .is_some_and(|t| t.goal.is_some());
        if (goal.is_some() || !has_one)
            && let Err(e) = super::goals::hang(ctx, &me, &task, g).await
        {
            eprintln!("warning: {e:#}");
        }
    }
    Ok(())
}

pub(crate) async fn unqueue(ctx: &Ctx) -> Result<()> {
    let Cmd::Unqueue { id } = &ctx.cli.cmd else {
        unreachable!()
    };
    let state = ctx.state().await?;
    let Some(q) = state.queued.get(id) else {
        bail!("no queued spawn {id} (`agent-fleet ps` lists them)");
    };
    let me = ctx.me().await?;
    if me.id != q.by {
        bail!("{id} was queued by {}; only it can drop it", q.by);
    }
    if let crate::queued::Phase::Left { outcome, .. } = &q.phase {
        bail!("{id} already left the queue: {outcome:?}");
    }
    let body = Known::SpawnUnqueued(SpawnUnqueued {
        outcome: Unqueued::Dropped,
        detail: format!("dropped by {}", me.id),
    });
    let project = q.project.clone();
    let target = q.request.target.clone();
    ctx.write(Envelope::new(me, project, body).re(id)).await?;
    // The write is not the drop: a start may have folded first, or it may be spooled.
    let after = ctx.state().await?;
    println!("{}", unqueue_report(&after, id, &target)?);
    Ok(())
}

pub(crate) async fn handoff(ctx: &Ctx) -> Result<()> {
    let Cmd::Handoff {
        agent,
        to,
        note,
        set,
        worktree,
        fresh,
        dry_run,
    } = &ctx.cli.cmd
    else {
        unreachable!()
    };
    // A handoff is refused without the hub, and folding the replica may write to it.
    let state = match dry_run {
        true => ctx.state_waiting().await?,
        false => ctx.state().await?,
    };
    let Some((_, sp)) =
        state::find_spawn_entry(&state, agent).map(|(id, sp)| (id.clone(), sp.clone()))
    else {
        bail!("{agent} has no spawn record; it was not spawned by the fleet");
    };
    if !crate::handoff::may_request(&sp.handoff, crate::handoff::Why::Manual) {
        bail!(
            "{} cannot be handed off now ({:?})",
            sp.request.name,
            sp.handoff
        );
    }
    let (mut cfg, cfg_dir) = crate::fleet_config::find_for(&ctx.cli.instance, &sp.request.repo)?;
    cfg.vars.extend(set.iter().cloned());
    let lead = state
        .roles
        .get(&sp.request.agent)
        .is_some_and(|r| r.level == crate::event::Level::DomainLead);
    let to = crate::handoff::handoff_to(&cfg, &sp.request.profile, to.as_deref(), lead)
        .with_context(|| {
            format!(
                "profile {:?} has no fallback; pass --to",
                sp.request.profile
            )
        })?;
    // #743: what closing the old pane stops or leaves, said before the request goes.
    let mut note = note.clone().unwrap_or_default();
    let mut warnings = Vec::new();
    let subs = spawn::live_sub_agents(&state, &sp.request.agent);
    if !subs.is_empty() {
        warnings.push(format!(
            "{} leads {}: once the handoff lands and its work has moved, they report to its replacement; if the old agent stays up, its host tells the lead which still do not",
            sp.request.name,
            subs.join(", ")
        ));
    }
    match handoff_shells(&state, &sp.request.agent, &ctx.host_name()).await {
        Ok(shells) if shells.is_empty() => warnings.push(format!(
            "{}: no shells found under its {} in the pane",
            sp.request.name,
            state
                .agents
                .get(&sp.request.agent)
                .and_then(|a| a.kind.as_deref())
                .unwrap_or("program")
        )),
        Ok(shells) => {
            warnings.push(format!(
                "closing {}'s pane stops its shells:\n  {}",
                sp.request.name,
                shells.join("\n  ")
            ));
            let line = format!(
                "Its pane ran these shells, stopped when it closed; restart what the work still needs: {}",
                shells.join("; ")
            );
            note = if note.is_empty() {
                line
            } else {
                format!("{note}\n\n{line}")
            };
        }
        Err(why) => warnings.push(format!(
            "{}'s background shells are unknown ({why}); closing its pane stops them",
            sp.request.name
        )),
    }
    let title = crate::brief::task_title(&state, &sp).await;
    let mut req = crate::handoff::handoff_request(
        &state,
        &cfg,
        &cfg_dir,
        &sp,
        &to,
        &note,
        &title,
        crate::fleet_config::machine_dir(&ctx.cli.instance).as_deref(),
    )?;
    crate::handoff::canonicalize_worktree_at_writer(&mut req, &ctx.host_name());
    let tree = handoff_tree_of(worktree.as_deref(), *fresh);
    // On the agent's host the disk answers for its tree; elsewhere the host's scan does.
    let local = req.host == ctx.host_name();
    crate::handoff::handoff_tree(&state, &sp, &mut req, &tree, local)?;
    if state.agents.contains_key(&req.agent) {
        bail!("{} is already up", req.agent);
    }
    for w in &warnings {
        eprintln!("warning: {w}");
    }
    // Everything above only reads; the dry run ends where the writing begins.
    let dry = dry_run.then(|| handoff_dry_run(&sp.request, &req, &cfg.profiles[&to]));
    let request = Envelope::new(
        ctx.me().await?,
        &sp.project,
        Known::SpawnRequested(Box::new(req)),
    );
    if let Some(said) = dry {
        ctx.client()?.check(&request)?;
        print!("{said}");
        return Ok(());
    }
    let id = ctx.write(request).await?;
    spawn::wait_result(&ctx.client()?, &id).await?;
    Ok(())
}

/// What `handoff --dry-run` prints of the request `req` that would replace `old`.
fn handoff_dry_run(
    old: &SpawnRequested,
    req: &SpawnRequested,
    prof: &crate::fleet_config::Profile,
) -> String {
    let model = crate::starts::model_of(&prof.args)
        .filter(|m| !m.is_empty())
        .unwrap_or_else(|| "not known: the profile's args have no --model".into());
    let name = match req.takes_name {
        Some(true) => format!(
            "{}, then {} once it is up",
            req.name,
            agent_id::short(&old.agent)
        ),
        _ => req.name.clone(),
    };
    let place = match req.place() {
        StartPlace::Tree(tree) => format!("{tree} on {}", req.branch),
        StartPlace::Checkout => format!("the main checkout of {}", req.repo),
        StartPlace::New => format!("a new worktree on {}", req.branch),
    };
    let level = req.level.map_or(String::new(), |l| l.to_string());
    format!(
        "dry run: nothing was asked for, nothing was written
handoff   {}
profile   {} (kind {})
model     {model}
host      {}
session   {}
name      {name}
place     {place}
level     {level}
lead      {}
not known: the host's limits. The host checks them, and the tree on its disk once more, when it takes the request, and may still refuse
--- brief ---
{}
",
        old.agent,
        req.profile,
        prof.kind,
        req.host,
        req.session,
        req.lead.as_deref().unwrap_or("nobody"),
        req.brief.trim_end(),
    )
}

/// Whether `text` tells its reader to ask the operator, rather than not to.
fn sends_to_the_operator(text: &str) -> bool {
    let text = text.to_lowercase();
    let flat = text.split_whitespace().collect::<Vec<_>>().join(" ");
    flat.match_indices("ask the operator").any(|(at, _)| {
        let before = flat[..at].trim_end_matches([' ', '"']);
        !["never", "not", "don't"]
            .iter()
            .any(|no| before.ends_with(no))
    })
}

/// `--profile` without `--reason` where there are classes: a reason is asked of an agent of the
/// fleet only (#2823). Anybody else goes through, and `why` says so. With the release's switch
/// off (`on`) everybody is refused, as before.
fn profile_without_reason(on: bool, an_agent: bool) -> Result<&'static str> {
    if !on || an_agent {
        bail!("--profile goes past the role's class: say why with --reason \"<why>\"");
    }
    Ok("profile named without a reason, not by an agent of the fleet")
}

#[cfg(test)]
mod unreasoned_tests {
    use super::*;

    #[test]
    fn only_an_agent_of_the_fleet_owes_a_reason_for_a_profile() {
        // Switch off: a person is refused as an agent is, in the words there were.
        for an_agent in [true, false] {
            let refused = profile_without_reason(false, an_agent).unwrap_err();
            assert_eq!(
                refused.to_string(),
                "--profile goes past the role's class: say why with --reason \"<why>\""
            );
        }
        assert!(profile_without_reason(true, true).is_err());
        let why = profile_without_reason(true, false).unwrap();
        assert!(why.ends_with("not by an agent of the fleet"), "{why}");
        // The pages' own examples are a person's: none of them names a reason or an estimate.
        let start = include_str!("../../docs/START.md");
        let spawns: Vec<&str> = (start.lines())
            .filter(|l| l.contains("agent-fleet spawn OWNER/NAME") && l.contains("--profile"))
            .collect();
        assert_eq!(spawns.len(), 3, "{spawns:?}");
        assert!(
            spawns
                .iter()
                .all(|l| !l.contains("--reason") && !l.contains("--estimate"))
        );
    }
}

/// A spawn that is queued and not refused: its machine is full, or its class is.
fn waits_for_room(e: &anyhow::Error) -> bool {
    e.downcast_ref::<spawn::OverLimits>().is_some()
        || e.downcast_ref::<spawn::ClassHeld>().is_some()
}

/// A queued spawn that waits and lets younger ones be tried. A machine over its limits is not
/// one: that ends the queue's pass.
fn waits_alone(e: &anyhow::Error) -> bool {
    e.downcast_ref::<spawn::CannotStart>().is_some()
        || e.downcast_ref::<spawn::ClassHeld>().is_some()
}

#[cfg(test)]
mod waits_tests {
    use super::*;

    #[test]
    fn a_held_class_waits_alone_and_a_full_machine_ends_the_pass() {
        let held = anyhow::Error::from(spawn::ClassHeld("x".into()));
        assert!(waits_alone(&held) && waits_for_room(&held));
        let full = anyhow::Error::from(spawn::OverLimits("x".into()));
        assert!(!waits_alone(&full) && waits_for_room(&full));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// #1750: a brief that sends an implementer to the operator is told apart from one that
    /// says not to.
    #[test]
    fn a_brief_that_sends_an_implementer_to_the_operator_is_noticed() {
        for text in ["Ask the operator which.", "then ask  the\noperator"] {
            assert!(sends_to_the_operator(text), "{text}");
        }
        for text in [
            "bring it to me",
            "never \"ask the operator\"",
            "do not ask the operator",
        ] {
            assert!(!sends_to_the_operator(text), "{text}");
        }
    }

    #[test]
    fn a_domain_lead_is_named_for_its_job_without_prefix_or_issue() {
        let name = |level, issue| default_name(level, "c-", issue, None, "UI lead");
        assert_eq!(name(Level::DomainLead, None), "ui-lead");
        assert_eq!(name(Level::DomainLead, Some(7)), "ui-lead");
        assert_eq!(name(Level::Implementer, None), "c-ui-lead");
        assert_eq!(name(Level::Implementer, Some(7)), "c-7");
    }

    #[test]
    fn a_retry_request_names_its_queue_entry_and_unqueue_says_what_happened() {
        let req: SpawnRequested = serde_json::from_value(serde_json::json!({
            "name": "a", "agent": "agent:h/s/a", "host": "h", "session": "s", "repo": "o/r",
            "branch": "a", "profile": "p", "brief": "", "why": ""
        }))
        .unwrap();
        let me = Actor {
            kind: crate::event::ActorKind::Agent,
            id: "agent:h/s/lead".into(),
        };
        let linked = spawn_request(me.clone(), "p", req.clone(), Some("Q1"));
        assert_eq!(linked.into_event().re.as_deref(), Some("Q1"));
        assert_eq!(spawn_request(me, "p", req, None).into_event().re, None);

        let mut s = State::default();
        let with = |outcome| crate::queued::Queued {
            request: serde_json::from_value(serde_json::json!({
                "target": "o/r#1", "args": [], "host": "h", "dir": "/w", "reason": "load"
            }))
            .unwrap(),
            by: "agent:h/s/lead".into(),
            project: "p".into(),
            since: chrono::Utc::now(),
            phase: crate::queued::Phase::Left {
                outcome,
                spawn: None,
                detail: String::new(),
                told: true,
                at: chrono::Utc::now(),
            },
            tell_sent: false,
        };
        s.queued.insert("d".into(), with(Unqueued::Dropped));
        s.queued.insert("s".into(), with(Unqueued::Started));
        assert!(
            unqueue_report(&s, "d", "o/r#1")
                .unwrap()
                .starts_with("dropped")
        );
        assert!(unqueue_report(&s, "s", "o/r#1").is_err());
        assert!(unqueue_report(&s, "gone", "o/r#1").is_err());
    }

    /// #1268: `--reviews` names a PR in full, and takes neither the PR's own branch nor the host's
    /// checkout, so its worktree never holds the PR's head.
    #[test]
    fn a_reviewer_spawn_names_a_pr_and_gets_its_own_tree() {
        assert_eq!(reviewed_pr("o/r#7").unwrap(), ("o/r".to_string(), 7));
        assert!(reviewed_pr("o/r").is_err());
        let args = ["agent-fleet", "spawn", "o/r", "--reviews", "o/r#7"];
        assert!(Cli::try_parse_from(args).is_ok());
        for extra in [&["--branch", "b"][..], &["--in-place"]] {
            assert!(Cli::try_parse_from(args.iter().chain(extra)).is_err());
        }
        let brief = review_brief("o/r", 7);
        assert!(brief.contains("agent-fleet verdict o/r#7"), "{brief}");
        assert!(brief.contains("agent-fleet review-posted o/r#7"), "{brief}");
    }

    /// #1268: a naming the fold would refuse starts no agent; a PR with no READY yet is fine.
    #[test]
    fn a_reviewer_spawn_the_fold_would_not_count_is_refused() {
        use crate::pr_lifecycle::{OpenPr, PrLifecycle};
        let (lead, dv, rv) = ("agent:h/s/lead", "agent:h/s/dv", "agent:h/s/rv7");
        let mut s = State::default();
        s.apply(
            &Envelope::new(
                Actor {
                    kind: event::ActorKind::Agent,
                    id: lead.into(),
                },
                "p",
                Known::AgentRole(event::AgentRole {
                    agent: lead.into(),
                    level: Some(Level::DomainLead),
                    lead: None,
                    domain: None,
                }),
            )
            .into_event(),
        );
        let why = |s: &State, agent: &str, by: &str| review_spawn_refused(s, "o/r", 7, agent, by);
        assert_eq!(why(&s, rv, lead), None);
        assert!(why(&s, rv, dv).is_some_and(|w| w.contains("is no lead or root")));
        s.prs.insert(
            State::verdict_key("o/r", 7),
            PrLifecycle::Open(Box::new(OpenPr {
                implementer: Some(dv.into()),
                ..Default::default()
            })),
        );
        assert_eq!(why(&s, rv, lead), None);
        assert!(why(&s, dv, lead).is_some_and(|w| w.contains("is the PR's author")));
    }

    /// #779: `handoff`'s tree flags, and clap refuses both at once.
    #[test]
    fn handoff_worktree_and_fresh_pick_the_tree() {
        let f = |a: &[&str]| match Cli::try_parse_from(a).unwrap().cmd {
            Cmd::Handoff {
                worktree, fresh, ..
            } => handoff_tree_of(worktree.as_deref(), fresh),
            _ => panic!("not handoff"),
        };
        assert_eq!(
            f(&["agent-fleet", "handoff", "a"]),
            crate::handoff::Tree::Recorded
        );
        assert_eq!(
            f(&["agent-fleet", "handoff", "a", "--fresh"]),
            crate::handoff::Tree::Fresh
        );
        assert_eq!(
            f(&["agent-fleet", "handoff", "a", "--worktree", "/w/t"]),
            crate::handoff::Tree::At("/w/t".into())
        );
        assert!(
            Cli::try_parse_from(["agent-fleet", "handoff", "a", "--fresh", "--worktree", "/w"])
                .is_err()
        );
    }

    #[test]
    fn holds_is_true_only_for_the_owner() {
        let mut s = State::default();
        s.tasks.insert(
            "task:p/1".into(),
            crate::state::task_for_test(
                "p",
                "t",
                TaskState::Working,
                Some("agent:h/s/a".into()),
                Utc::now(),
            ),
        );
        assert!(holds(Some(&s), "task:p/1", "agent:h/s/a"));
        assert!(!holds(Some(&s), "task:p/1", "agent:h/s/b"));
        assert!(!holds(Some(&s), "task:p/2", "agent:h/s/a"));
        assert!(!holds(None, "task:p/1", "agent:h/s/a"));
    }

    #[test]
    fn a_finished_task_is_not_open_for_the_spawn_assignment_fallback() {
        let t0 = Utc::now();
        let mut s = State::default();
        s.tasks.insert(
            "task:p/1".into(),
            crate::state::task_for_test(
                "p",
                "t",
                TaskState::Completed,
                Some("agent:h/s/a".into()),
                t0,
            ),
        );
        s.tasks.insert(
            "task:p/2".into(),
            crate::state::task_for_test("p", "t", TaskState::Working, None, t0),
        );
        // A claim of the finished one names what closed it.
        assert_eq!(
            finished_by(&s, "task:p/1"),
            s.tasks["task:p/1"].terminal().map(str::to_string)
        );
        assert!(finished_by(&s, "task:p/1").is_some());
        assert_eq!(finished_by(&s, "task:p/2"), None);
        assert!(!spawn_fallback_may_assign(Some(&s), "task:p/1"));
        assert!(spawn_fallback_may_assign(Some(&s), "task:p/2"));
        assert!(spawn_fallback_may_assign(Some(&s), "task:p/never-created"));
        assert!(
            !spawn_fallback_may_assign(None, "task:p/1"),
            "an unreadable hub state is not proof the task is open"
        );
    }
}

#[cfg(test)]
mod sample_tests {
    use super::*;

    #[test]
    fn the_spawn_it_runs_parses_and_is_never_queued() {
        let cmd = sample_spawn("o/demo", "scripts-o-demo", "/b.md", "p", "h").unwrap();
        let Cmd::Spawn {
            target,
            brief,
            host,
            no_queue,
            ..
        } = cmd
        else {
            panic!("not a spawn")
        };
        assert_eq!(target, "o/demo");
        assert_eq!(brief, Some("/b.md".into()));
        assert_eq!(host.as_deref(), Some("h"));
        assert!(no_queue);
    }

    #[test]
    fn before_the_yes_it_says_what_runs_and_what_is_only_asked() {
        use crate::repo_scripts::Found;
        let said = sample_says("o/demo", "claude", &Found::Uses("./dev setup".into()));
        assert!(said.contains("first runs this repository's own `./dev setup`"));
        assert!(said.contains("nothing holds it to that"), "{said}");
        assert!(!said.contains("read-only"), "{said}");
        let said = sample_says("o/demo", "claude", &Found::Unknown);
        assert!(said.contains("if it finds one"), "{said}");
    }

    #[test]
    fn its_brief_says_whom_to_send_the_result_to() {
        let brief = sample_brief("o/demo", "agent:h/s/lead");
        assert!(
            brief.contains("agent-fleet tell agent:h/s/lead DONE o/demo"),
            "{brief}"
        );
    }
}
