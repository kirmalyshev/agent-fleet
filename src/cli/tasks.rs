//! Tasks and what hangs on them: `task`, `dep`, `block` and `unblock`, `ask`, the one-shot
//! `migrate` (#785), and `repo rm`, which disconnects a repository and cancels its open tasks
//! unless another live host still serves it.

use crate::cli::writes;
use crate::client::Refused;
use crate::state::decisions::search::{self, Sought};
use crate::*;

/// The one-shot backlog sweep: cancel every open task with no live owner and resolve the
/// blockers open on those tasks, through the existing event types.
/// `task add --after`: one `task.dep.added` per task not already recorded, written only once
/// the task is the writer's to shape (assigned to it, or queued with no owner).
async fn add_deps(
    ctx: &Ctx,
    client: &Client,
    me: &Actor,
    project: &str,
    task: &str,
    known: &State,
    after: &[String],
) -> Result<()> {
    for on in after {
        let on = ctx.task_id(on);
        if known
            .tasks
            .get(task)
            .is_some_and(|t| t.blocked_by.contains(&on))
        {
            continue;
        }
        let dep = Envelope::new(me.clone(), project, Known::DepAdded(Dep { on: on.clone() }));
        client.write(&dep.task(task)).await?;
        println!("{task} waits on {on}");
    }
    Ok(())
}

async fn sweep_orphaned_tasks(ctx: &Ctx) -> Result<()> {
    // A bulk cancel must not be chosen from a stale replica and then spooled.
    let client = ctx.client()?;
    let flushed = client.flush_spool().await?;
    if flushed.left > 0 {
        bail!(
            "{} earlier writes are still spooled ({}); not sweeping from a state they have not reached",
            flushed.left,
            flushed.stuck.unwrap_or_else(|| client.replaying())
        );
    }
    let state = client
        .state()
        .await
        .context("read the hub's state for the orphan sweep")?;
    let tasks: Vec<String> = state
        .orphaned_tasks()
        .iter()
        .map(|t| (*t).to_string())
        .collect();
    if tasks.is_empty() {
        println!("no orphaned open tasks");
        return Ok(());
    }
    let me = ctx.me().await?;
    let mut resolved = 0usize;
    let mut canceled = 0usize;
    let mut failed: Vec<String> = Vec::new();
    for task in &tasks {
        let project = ctx.project_of(task);
        // Resolve first: a crash before the cancel leaves the task in the next sweep's list.
        // Releasing before the cancel gives the close its retired reason, and is retry-safe
        // because a swept task is past `submitted` or its owner was already gone.
        let blockers: Vec<String> = state
            .blockers
            .iter()
            .filter(|(_, b)| b.task.as_deref() == Some(task))
            .map(|(id, _)| id.clone())
            .collect();
        let mut refusal = None;
        for blocker in blockers {
            let resolve = Envelope::new(
                me.clone(),
                project.clone(),
                Known::BlockerResolved(BlockerResolved {
                    note: Some("orphaned task canceled".into()),
                }),
            )
            .re(blocker);
            if let Err(err) = client.write_unspooled(&resolve).await {
                refusal = Some(format!("{task}: {err:#}"));
                break;
            }
            resolved += 1;
        }
        let attempt = state.tasks.get(task).and_then(|t| t.attempt());
        if refusal.is_none() {
            let mut release = Envelope::new(
                me.clone(),
                project.clone(),
                Known::TaskUnassigned(TaskUnassigned {
                    reason: Some("retired".into()),
                }),
            )
            .task(task.clone());
            if let Some(attempt) = attempt {
                release = release.re(attempt);
            }
            if let Err(err) = client.write_unspooled(&release).await {
                refusal = Some(format!("{task}: {err:#}"));
            }
        }
        if refusal.is_none() {
            let mut cancel = Envelope::new(
                me.clone(),
                project.clone(),
                Known::TaskState(TaskStateChanged {
                    state: TaskState::Canceled,
                    reason: None,
                }),
            )
            .task(task.clone());
            if let Some(attempt) = attempt {
                cancel = cancel.re(attempt);
            }
            if let Err(err) = client.write_unspooled(&cancel).await {
                refusal = Some(format!("{task}: {err:#}"));
            }
        }
        match refusal {
            Some(why) => failed.push(why),
            None => canceled += 1,
        }
    }
    println!("canceled {canceled} orphaned open tasks, resolved {resolved} open blockers");
    if !failed.is_empty() {
        bail!(
            "orphan sweep could not write {} task(s): {}",
            failed.len(),
            failed.join("; ")
        );
    }
    Ok(())
}

/// `repo rm`: the checkout leaves this machine's config, then the repository's open tasks
/// end — GitHub is the record and the record just left this machine's sight (#785). The
/// disconnect always stands; the cancels need the hub and an agent identity the task writer
/// rules accept, and are skipped when another live host still serves the repository.
async fn repo_rm(ctx: &Ctx, dir: &std::path::Path, repo: &str) -> Result<()> {
    let token = setup::server_entry(dir, repo)
        .ok()
        .flatten()
        .and_then(|e| e.token_file);
    setup::rm(dir, repo)?;
    println!("disconnected {repo}");
    if let Some(file) = token {
        println!("its token's file {file} is still there");
    }
    let client = match ctx.client() {
        Ok(client) => client,
        Err(err) => {
            eprintln!("agent-fleet: no hub ({err:#}); the open tasks of {repo} stay open");
            return Ok(());
        }
    };
    let flushed = client.flush_spool().await?;
    if flushed.left > 0 {
        eprintln!(
            "agent-fleet: {} earlier writes are still spooled; the open tasks of {repo} stay open",
            flushed.left
        );
        return Ok(());
    }
    let state = client
        .state()
        .await
        .context("read the hub's state for the repository's open tasks")?;
    let ours = ctx.host_name();
    let still = state.hosts.iter().find(|(name, h)| {
        name.as_str() != ours
            && Utc::now() - h.ts < chrono::Duration::minutes(5)
            && h.repos.iter().any(|r| r == repo)
    });
    if let Some((other, _)) = still {
        println!("{repo} is still served by host {other}; its tasks stay open");
        return Ok(());
    }
    let tasks: Vec<String> = state
        .tasks
        .iter()
        .filter(|(_, t)| {
            !t.state().is_terminal() && crate::brief::names_repo(repo, &t.project, t.url.as_deref())
        })
        .map(|(id, _)| id.clone())
        .collect();
    if tasks.is_empty() {
        return Ok(());
    }
    let me = match ctx.me().await {
        Ok(me) => me,
        Err(_) => {
            eprintln!(
                "agent-fleet: {} open task(s) of {repo} stay open: rerun as an agent (--as) that may end them, or leave them to a sweep",
                tasks.len()
            );
            return Ok(());
        }
    };
    let mut resolved = 0usize;
    let mut canceled = 0usize;
    let mut refused: Vec<String> = Vec::new();
    for task in &tasks {
        let project = ctx.project_of(task);
        let attempt = state.tasks.get(task).and_then(|t| t.attempt());
        let mut cancel = Envelope::new(
            me.clone(),
            project.clone(),
            Known::TaskState(TaskStateChanged {
                state: TaskState::Canceled,
                reason: None,
            }),
        )
        .task(task.clone());
        if let Some(attempt) = attempt {
            cancel = cancel.re(attempt);
        }
        // Refuse first: nothing changes for a task whose end the fold would not take.
        if let Some(why) = state.refuses_task_event(&cancel.clone().into_event()) {
            refused.push(format!("{task}: {why}"));
            continue;
        }
        let mut refusal = None;
        if let Err(err) = client.write_unspooled(&cancel).await {
            refusal = Some(format!("{task}: {err:#}"));
        }
        // Its open blockers resolve once the cancel stands.
        if refusal.is_none() {
            let blockers: Vec<String> = state
                .blockers
                .iter()
                .filter(|(_, b)| b.task.as_deref() == Some(task))
                .map(|(id, _)| id.clone())
                .collect();
            for blocker in blockers {
                let resolve = Envelope::new(
                    me.clone(),
                    project.clone(),
                    Known::BlockerResolved(BlockerResolved {
                        note: Some(format!("{repo} disconnected")),
                    }),
                )
                .re(blocker);
                if let Err(err) = client.write_unspooled(&resolve).await {
                    refusal = Some(format!("{task}: {err:#}"));
                    break;
                }
                resolved += 1;
            }
        }
        match refusal {
            Some(why) => refused.push(why),
            None => canceled += 1,
        }
    }
    println!("canceled {canceled} open tasks of {repo}, resolved {resolved} open blockers");
    if !refused.is_empty() {
        eprintln!(
            "agent-fleet: {}: could not end {} task(s): {}",
            me.id,
            refused.len(),
            refused.join("; ")
        );
    }
    Ok(())
}

/// `migrate`: the one-shot #785 pass over every open task. GitHub is the record: a task
/// whose record closed ends, a task that names no record ends when its repository is gone
/// — and every end needs the owner gone for good, retired or remembered no more: live work
/// and a merely-away owner's task stay, the latter for the host check and the owner to
/// finish. A dry run lists the buckets;
/// `--apply` writes the ends as the caller, who must be the root coordinator for the writes
/// to land.
async fn migrate_tasks(
    ctx: &Ctx,
    gh: &str,
    apply: bool,
    cfg_dir: Option<&std::path::Path>,
) -> Result<()> {
    let client = ctx.client()?;
    let flushed = client.flush_spool().await?;
    if flushed.left > 0 {
        bail!(
            "{} earlier writes are still spooled ({}); not migrating from a state they have not reached",
            flushed.left,
            flushed.stuck.unwrap_or_else(|| client.replaying())
        );
    }
    let state = client
        .state()
        .await
        .context("read the hub's state for the migration")?;
    // The repositories a host's latest report serves — silence is not disconnection — plus
    // this machine's own fleet.toml. A repository is gone only when no config and no host
    // ever named it (or it was `repo rm`'d), never because a host went quiet.
    let mut connected: BTreeMap<String, PathBuf> = BTreeMap::new();
    for h in state.hosts.values() {
        for repo in &h.repos {
            connected.entry(repo.clone()).or_default();
        }
    }
    if let Some(dir) = cfg_dir
        && let Ok(mine) = crate::fleet_config::registered(dir)
    {
        connected.extend(mine);
    }
    let mut by_repo: BTreeMap<String, Vec<(String, chores::Record, bool)>> = BTreeMap::new();
    let mut no_issue: Vec<String> = Vec::new();
    let mut repo_gone: Vec<String> = Vec::new();
    let mut stay = 0usize;
    for (id, t) in &state.tasks {
        if t.state().is_terminal() {
            continue;
        }
        // Live work stays whatever the record says, and so does the task of an owner
        // that is merely away — a listing gap is not gone. A task ends only when its
        // owner is gone for good (`State::gone_for_good`).
        let owner_gone = match t.owner_or_last_owner() {
            Some(owner) => state.gone_for_good(owner, chrono::Utc::now()),
            None => t.state() != TaskState::Submitted,
        };
        match chores::record_of(id, t.url.as_deref(), &connected) {
            Some(rec) if connected.contains_key(&rec.repo) => {
                // The record decides a task nobody holds — a live or merely-away owner's
                // stay is the host check's to end and to tell about; a bare line or a
                // repository gone stays the queue's call below.
                by_repo.entry(rec.repo.clone()).or_default().push((
                    id.clone(),
                    rec,
                    owner_gone || t.owner_or_last_owner().is_none(),
                ));
            }
            Some(_) => {
                if owner_gone {
                    repo_gone.push(id.clone());
                } else {
                    stay += 1;
                }
            }
            None => {
                if let Some((p, _)) = state::issue_of(id) {
                    // A record no connected repository resolves: gone, or ambiguous between
                    // two of the same name — which stays, as it does for the hosts' check.
                    match connected
                        .keys()
                        .filter(|r| state::task_project(r) == p)
                        .count()
                    {
                        0 if owner_gone => repo_gone.push(id.clone()),
                        _ => stay += 1,
                    }
                } else if !owner_gone {
                    stay += 1;
                } else if !connected
                    .keys()
                    .any(|r| state::task_project(r) == t.project)
                {
                    repo_gone.push(id.clone());
                } else {
                    no_issue.push(id.clone());
                }
            }
        }
    }
    // Only GitHub is asked: a namesake there would answer for a repository that is elsewhere.
    let (asked, elsewhere) = on_github(by_repo, crate::forge::to_ask);
    stay += elsewhere;
    let mut closed: Vec<(String, TaskState)> = Vec::new();
    for (repo, want) in asked {
        let recs: Vec<u64> = want.iter().map(|(_, r, _)| r.n).collect();
        match crate::forge::record_states(gh, &repo, &recs).await {
            Ok(got) => {
                for (id, rec, gone) in want {
                    match got.get(&rec.n).and_then(crate::forge::Told::task_end) {
                        // A closed record ends an ownerless task here; one whose owner
                        // still stands is the host check's to end — and to tell about.
                        Some(state) if gone => closed.push((id, state)),
                        _ => stay += 1,
                    }
                }
            }
            Err(e) => {
                eprintln!("agent-fleet migrate: {repo}: {e:#}; its tasks stay");
                stay += want.len();
            }
        }
    }
    let list = |what: &str, tasks: &[String]| {
        for id in tasks {
            println!("  {what} {id}");
        }
    };
    for (id, state) in &closed {
        println!("  closed {id} ({state:?})");
    }
    list("no-issue", &no_issue);
    list("repo-gone", &repo_gone);
    println!(
        "closed {}, no-issue {}, repo gone {}, stay {}",
        closed.len(),
        no_issue.len(),
        repo_gone.len(),
        stay
    );
    if !apply {
        println!("dry run; rerun with --apply to write these ends");
        return Ok(());
    }
    let me = ctx.me().await?;
    if !state
        .roles
        .get(&me.id)
        .is_some_and(|r| r.level == Level::RootCoordinator)
    {
        bail!("run migrate --apply as the root coordinator");
    }
    let ends: Vec<(String, TaskState)> = closed
        .into_iter()
        .chain(no_issue.into_iter().map(|id| (id, TaskState::Canceled)))
        .chain(repo_gone.into_iter().map(|id| (id, TaskState::Canceled)))
        .collect();
    let mut resolved = 0usize;
    let mut wrote = 0usize;
    let mut refused: Vec<String> = Vec::new();
    for (task, outcome) in &ends {
        let project = ctx.project_of(task);
        let attempt = state.tasks.get(task).and_then(|t| t.attempt());
        let mut end = Envelope::new(
            me.clone(),
            project.clone(),
            Known::TaskState(TaskStateChanged {
                state: *outcome,
                reason: None,
            }),
        )
        .task(task.clone());
        if let Some(attempt) = attempt {
            end = end.re(attempt);
        }
        // Refuse first: nothing changes for a task whose end the fold would not take.
        if let Some(why) = state.refuses_task_event(&end.clone().into_event()) {
            refused.push(format!("{task}: {why}"));
            continue;
        }
        let mut refusal = None;
        if let Err(err) = client.write_unspooled(&end).await {
            refusal = Some(format!("{task}: {err:#}"));
        }
        // Its open blockers resolve once the end stands.
        if refusal.is_none() {
            let blockers: Vec<String> = state
                .blockers
                .iter()
                .filter(|(_, b)| b.task.as_deref() == Some(task))
                .map(|(id, _)| id.clone())
                .collect();
            for blocker in blockers {
                let resolve = Envelope::new(
                    me.clone(),
                    project.clone(),
                    Known::BlockerResolved(BlockerResolved {
                        note: Some("migrate: task ended".into()),
                    }),
                )
                .re(blocker);
                if let Err(err) = client.write_unspooled(&resolve).await {
                    refusal = Some(format!("{task}: {err:#}"));
                    break;
                }
                resolved += 1;
            }
        }
        match refusal {
            Some(why) => refused.push(why),
            None => wrote += 1,
        }
    }
    println!("ended {wrote} tasks, resolved {resolved} open blockers");
    if !refused.is_empty() {
        bail!(
            "migrate could not write {} task(s): {}",
            refused.len(),
            refused.join("; ")
        );
    }
    Ok(())
}

/// The `task.assigned` that `task add` writes. A reclaim of a finished task names the terminal
/// state it reopens: the hub refuses one that does not.
fn claim_of(
    known: &State,
    me: Actor,
    project: &str,
    task: &str,
    agent: &str,
    lead: Option<String>,
) -> Envelope<Known> {
    let assigned = Envelope::new(
        me,
        project,
        Known::TaskAssigned(TaskAssigned {
            expect: None,
            agent: agent.to_string(),
            lead,
        }),
    )
    .task(task);
    match known.tasks.get(task).and_then(|t| t.terminal()) {
        Some(terminal) => assigned.re(terminal),
        None => assigned,
    }
}

pub(crate) async fn rm_repo(ctx: &Ctx) -> Result<()> {
    let Cmd::Repo {
        cmd: RepoCmd::Rm { repo },
    } = &ctx.cli.cmd
    else {
        unreachable!()
    };
    let dir = crate::fleet_config::machine_dir(&ctx.cli.instance)
        .context("no user config dir; set AGENT_FLEET_CONFIG_DIR")?;
    repo_rm(ctx, &dir, repo).await?;
    Ok(())
}

pub(crate) async fn migrate(ctx: &Ctx) -> Result<()> {
    let Cmd::Migrate { apply } = &ctx.cli.cmd else {
        unreachable!()
    };
    let gh = crate::forge::program();
    migrate_tasks(
        ctx,
        &gh,
        *apply,
        crate::fleet_config::machine_dir(&ctx.cli.instance).as_deref(),
    )
    .await?;
    Ok(())
}

/// What `task add` asked about the task's goal, once the task is as asked.
async fn on_goal(ctx: &Ctx, me: &Actor, task: &str, goal: Option<&str>, off: bool) -> Result<()> {
    if let Some(g) = goal {
        cli::goals::hang(ctx, me, task, g).await?;
    }
    if off && let Some(g) = cli::goals::take_off(ctx, me, task).await? {
        println!("{task} is off {g}");
    }
    Ok(())
}

pub(crate) async fn task(ctx: &Ctx, now: DateTime<Utc>) -> Result<()> {
    let Cmd::Task { cmd } = &ctx.cli.cmd else {
        unreachable!()
    };
    match cmd {
        TaskCmd::Link {
            task,
            url,
            title,
            source,
            remove,
        } => {
            let link = writes::NewLink::of(url, title.as_deref(), *source, *remove);
            return writes::task_link(ctx, &ctx.task_id(task), link).await;
        }
        TaskCmd::Add {
            task,
            title,
            url,
            to,
            lead,
            queued,
            after,
            goal,
            no_goal,
            due,
        } => {
            // Refused before anything is written.
            let due = due
                .as_deref()
                .map(|d| cli::due::due_at(d, now))
                .transpose()?;
            let task = ctx.task_id(task);
            let project = ctx.project_of(&task);
            let me = ctx.me().await?;
            let agent = match to {
                Some(a) => ctx.resolve_agent(a).await?,
                None => me.id.clone(),
            };
            let client = ctx.client()?;
            let known = client.state().await.map_err(|err| {
                anyhow::anyhow!(
                    "hub unreachable ({err}); task add is exclusive, so it is refused, not spooled"
                )
            })?;
            let new = !known.tasks.contains_key(&task);
            // Only what this command would write: an older task keeps its title.
            if new && let Some(title) = title {
                crate::short_title::refuse_long(title)?;
            }
            // Asked for: refused before anything is written. Inherited: only for new work.
            let goal = match goal {
                Some(g) => Some(cli::goals::goal_id(g)),
                None if *no_goal => None,
                None => new.then(|| cli::goals::inherited(&known, &me.id)).flatten(),
            };
            let off = *no_goal && !new && cli::goals::hung(&known, &me, &task)?.is_some();
            if due.is_some() {
                cli::due::may_set_due(&known, &me, &task)?;
            }
            if let Some(g) = &goal {
                cli::goals::open_goal(&known, g)?;
                // Refused by its stage (#3035) before the task is made, not half-way.
                let hung = (known.tasks.get(&task))
                    .is_some_and(|t| t.goal.as_ref().is_some_and(|x| x.goal == *g));
                let holder = (!*queued).then_some(agent.as_str());
                let leads = holder.is_some_and(|a| known.is_lead_role(a));
                if !hung && let Some(why) = known.refuses_holding(g, &task, holder, leads) {
                    bail!(why);
                }
            }
            if new {
                let title = title.clone().unwrap_or_else(|| task.clone());
                let created = Envelope::new(
                    me.clone(),
                    &project,
                    Known::TaskCreated(TaskCreated {
                        title,
                        url: url.clone(),
                    }),
                );
                client.write_exclusive(&created.task(&task)).await?;
            }
            if *queued {
                if let Some(owner) = known.owner_of(&task) {
                    bail!("{task} is held by {owner}; --queued records only a task nobody owns");
                }
                if let Some(t) = known.tasks.get(&task)
                    && t.state().is_terminal()
                {
                    bail!(
                        "{task} is {:?}; --queued cannot reopen a finished task (assign it with `task add --to <agent>` to reclaim it)",
                        t.state()
                    );
                }
                add_deps(ctx, &client, &me, &project, &task, &known, after).await?;
                on_goal(ctx, &me, &task, goal.as_deref(), off).await?;
                println!("{task} queued, no owner");
                return add_due(ctx, &task, due).await;
            }
            if known.owner_of(&task) == Some(agent.as_str()) {
                println!("{task} is already assigned to {agent}");
                add_deps(ctx, &client, &me, &project, &task, &known, after).await?;
                on_goal(ctx, &me, &task, goal.as_deref(), off).await?;
                return add_due(ctx, &task, due).await;
            }
            let assigned = claim_of(&known, me.clone(), &project, &task, &agent, lead.clone());
            let id = assigned.id.clone();
            client.write_exclusive(&assigned).await?;
            println!("task.assigned {id}: {task} → {agent}");
            add_deps(ctx, &client, &me, &project, &task, &known, after).await?;
            on_goal(ctx, &me, &task, goal.as_deref(), off).await?;
            add_due(ctx, &task, due).await?;
        }
        TaskCmd::Due { task, when, .. } => {
            let due = when
                .as_deref()
                .map(|d| cli::due::due_at(d, now))
                .transpose()?;
            cli::due::set_due(ctx, task, due).await?;
        }
        TaskCmd::OffGoal { task } => {
            let task = ctx.task_id(task);
            let me = ctx.me().await?;
            let state = ctx.client()?.state().await?;
            if let Some(t) = state.tasks.get(&task)
                && t.state().is_terminal()
            {
                bail!(
                    "{task} is {:?}: a finished task stays on its goal",
                    t.state()
                );
            }
            match cli::goals::take_off(ctx, &me, &task).await? {
                Some(g) => println!("{task} is off {g}"),
                None => println!("{task} hangs on no goal"),
            }
        }
        TaskCmd::Before { task, before } => {
            let task = ctx.task_id(task);
            let body = Known::TaskOrdered(TaskOrdered {
                before: before.as_deref().map(|b| ctx.task_id(b)),
            });
            let e = Envelope::new(ctx.me().await?, ctx.project_of(&task), body).task(&task);
            cli::goals::order(ctx, e).await?;
        }
        TaskCmd::Rm { orphaned: true, .. } => {
            sweep_orphaned_tasks(ctx).await?;
        }
        TaskCmd::Rm {
            task: Some(task),
            release: true,
            ..
        } => {
            ctx.task_event(task, Known::TaskUnassigned(TaskUnassigned { reason: None }))
                .await?;
        }
        TaskCmd::Rm {
            task: Some(task),
            release: false,
            ..
        } => {
            ctx.task_event(
                task,
                Known::TaskState(TaskStateChanged {
                    state: TaskState::Canceled,
                    reason: None,
                }),
            )
            .await?;
        }
        TaskCmd::Rm { task: None, .. } => {
            unreachable!("clap requires a task without --orphaned")
        }
        TaskCmd::Done { .. } => cli::ended::done(ctx, &crate::forge::program(), now).await?,
        TaskCmd::Ls { all } => print!("{}", ui::tasks(&ctx.state_to_show().await?, *all, now)),
        TaskCmd::Rename {
            task,
            new_slug,
            title,
        } => {
            let id = ctx.task_id(task);
            let project = id.rsplit_once('/').map_or("", |(p, _)| p);
            if let Some(slug) = new_slug
                && (slug.is_empty()
                    || slug.contains(|c: char| c == '/' || c == ':' || c.is_whitespace()))
            {
                bail!(
                    "{slug:?} is not a slug: give the new slug alone, with no `/`, `:` or spaces"
                );
            }
            if let Some(title) = title {
                crate::short_title::refuse_long(title)?;
            }
            let to = new_slug.as_ref().map(|slug| format!("{project}/{slug}"));
            if to.as_deref() == Some(id.as_str()) && title.is_none() {
                bail!("{id} already has that slug: nothing changed");
            }
            let body = Known::TaskRenamed(event::TaskRenamed {
                to: to.clone(),
                title: title.clone(),
            });
            let e = Envelope::new(ctx.me().await?, ctx.project_of(&id), body).task(&id);
            // Refused by the hub when the new id is taken; never spooled.
            ctx.client()?.write_unspooled(&e).await?;
            println!(
                "renamed {id}{}{}; the old slug still names it",
                to.map(|t| format!(" to {t}")).unwrap_or_default(),
                title
                    .as_ref()
                    .map(|t| format!(", titled {t:?}"))
                    .unwrap_or_default()
            );
        }
        TaskCmd::Show { task } => {
            let state = ctx.state().await?;
            let id = ctx.task_id(task);
            let id = state.renamed_to(&id).cloned().unwrap_or(id);
            match ui::task(&state, &id, now) {
                Some(text) => print!("{text}"),
                None => bail!("no task {id}"),
            }
        }
    }
    Ok(())
}

/// `task add --due`, once the task is there.
async fn add_due(ctx: &Ctx, task: &str, due: Option<DateTime<Utc>>) -> Result<()> {
    let Some(due) = due else { return Ok(()) };
    cli::due::set_due(ctx, task, Some(due))
        .await
        .context("the task is added, its due time is not")
}

/// Whether a spooled event creates `id` (`task.created`, or a rename to it).
fn spool_creates(spool: &std::path::Path, id: &str) -> bool {
    std::fs::read_to_string(spool)
        .unwrap_or_default()
        .lines()
        .filter_map(|l| serde_json::from_str::<Envelope<Known>>(l).ok())
        .any(|e| match &e.body {
            Known::TaskCreated(_) => e.task.as_deref() == Some(id),
            Known::TaskRenamed(r) => r.to.as_deref() == Some(id),
            _ => false,
        })
}

pub(crate) async fn dep(ctx: &Ctx) -> Result<()> {
    let Cmd::Dep { cmd } = &ctx.cli.cmd else {
        unreachable!()
    };
    let (task, body) = match cmd {
        DepCmd::Add { task, on } => (
            task,
            Known::DepAdded(Dep {
                on: ctx.task_id(on),
            }),
        ),
        DepCmd::Rm { task, on } => (
            task,
            Known::DepRemoved(Dep {
                on: ctx.task_id(on),
            }),
        ),
    };
    // The hub refuses a dep on a task it has never seen ("no task X"), so a spooled one would be
    // rejected later after the CLI said it replays (#608). Offline, the replica plus the tasks
    // the spool will create are what the hub will have when it replays in order.
    if let Ok((state, _)) = ctx.snapshot_state().await {
        let id = ctx.task_id(task);
        if !state.tasks.contains_key(&id)
            && state.renamed_to(&id).is_none()
            && !spool_creates(&ctx.paths.spool(), &id)
        {
            bail!(
                "no task {id}: create it first (`task add`); if it was created elsewhere, retry when the hub is back"
            );
        }
    }
    ctx.task_event(task, body).await?;
    Ok(())
}

pub(crate) async fn block(ctx: &Ctx) -> Result<()> {
    let Cmd::Block {
        task,
        what,
        owner,
        until,
        wake_at,
        pid,
    } = &ctx.cli.cmd
    else {
        unreachable!()
    };
    let started = match pid {
        Some(p) => match scan::Procs::read().0.get(p) {
            Some(proc) => proc.started,
            None => bail!("pid {p}: no such process"),
        },
        None => None,
    };
    let body = BlockerRaised {
        agent: None,
        what: what.clone(),
        owner: owner.clone(),
        unblocks_when: until.clone(),
        wake_at: *wake_at,
        pid: *pid,
        started,
    };
    ctx.task_event(task, Known::BlockerRaised(body)).await?;
    Ok(())
}

/// `wait`: one task-less blocker of the agent's own, replacing its earlier one (#254).
pub(crate) async fn wait(ctx: &Ctx) -> Result<()> {
    let Cmd::Wait {
        reason,
        until,
        clear,
    } = &ctx.cli.cmd
    else {
        unreachable!()
    };
    let reason = match (reason, clear) {
        (Some(r), false) => Some(r),
        (None, true) => None,
        _ => bail!("give a reason, or --clear"),
    };
    let me = ctx.me().await?;
    let s = ctx.client()?.state().await?;
    for (id, b) in &s.blockers {
        if b.task.is_none() && b.owner.is_none() && b.agent.is_none() && b.by == me.id {
            let e = Envelope::new(
                me.clone(),
                &ctx.cli.project,
                Known::BlockerResolved(BlockerResolved { note: None }),
            );
            ctx.write(e.re(id)).await?;
        }
    }
    if let Some(what) = reason {
        let body = BlockerRaised {
            agent: None,
            what: what.clone(),
            owner: None,
            unblocks_when: until.clone(),
            pid: None,
            started: None,
            wake_at: None,
        };
        ctx.write(Envelope::new(
            me,
            &ctx.cli.project,
            Known::BlockerRaised(body),
        ))
        .await?;
    } else {
        // The wait is one way of three to be held; say what stays, so it is not a surprise.
        let mut none = true;
        // The agent works, as it runs this: its lead's word is asked apart from what holds it now.
        let now = Utc::now();
        let kept = (s.kept(&me.id, now)).map(|(id, b)| crate::doctor::AgentHold::Kept { id, b });
        let holds = crate::doctor::holds_of(&s, &me.id, now)
            .filter(|h| !matches!(h, crate::doctor::AgentHold::Kept { .. }));
        for line in holds.chain(kept).filter_map(|h| still_held(&h)) {
            println!("{line}");
            none = false;
        }
        if none {
            println!("nothing holds you now");
        }
    }
    Ok(())
}

/// What `wait --clear` leaves holding its caller, and how that ends. `None` for a wait of its
/// own, which the clear has just ended.
fn still_held(h: &crate::doctor::AgentHold<'_>) -> Option<String> {
    use crate::doctor::AgentHold;
    match h {
        AgentHold::Blocker { id, task, b } => Some(format!(
            "still held: {task}: {} (set by {}, since {}); ends with: agent-fleet unblock {id}",
            b.what,
            b.by,
            b.since.format("%-d %b %H:%MZ")
        )),
        AgentHold::Dep { task, dep } => Some(format!(
            "still held: {task} waits for {dep}; ends when that task does"
        )),
        AgentHold::Kept { id, b } => Some(format!(
            "still held: {} (set by {}, since {}); ends with: agent-fleet unblock {id}",
            b.what,
            b.by,
            b.since.format("%-d %b %H:%MZ")
        )),
        AgentHold::Wait(_) => None,
    }
}

/// What the hub and its log say of the id `unblock` is given.
enum Named {
    Open,
    Ended,
    /// Nobody knows it, or its hold went without an end and may stand under another id: with
    /// the caller's open holds.
    Unknown(Vec<String>),
}

async fn named(ctx: &Ctx, me: &str, id: &str) -> Result<Named> {
    let client = ctx.client()?;
    // A raise of a moment ago may wait in the spool. A flush that fails shows in the read.
    let _ = client.flush_spool().await;
    let s = client.state().await?;
    let waits = || std::fs::read_to_string(ctx.paths.spool()).is_ok_and(|all| all.contains(id));
    if s.blockers.contains_key(id) || waits() {
        return Ok(Named::Open);
    }
    let log = client
        .events_of(&["blocker.raised", "blocker.resolved"], None)
        .await?;
    let ended = log.iter().any(|e| match &e.body {
        Body::Known(Known::BlockerResolved(_)) => e.re.as_deref() == Some(id),
        // Ended with no word of its own: a word that an agent rests goes for good, and so do
        // the holds of a task that has ended. A hold that a restart dropped is neither.
        Body::Known(Known::BlockerRaised(b)) => {
            let over = |task: &String| (s.tasks.get(task)).is_none_or(|t| t.state().is_terminal());
            e.id == id && (b.agent.is_some() || e.task.as_ref().is_some_and(over))
        }
        _ => false,
    });
    Ok(match ended {
        true => Named::Ended,
        false => Named::Unknown(open_holds(&s, me, Utc::now())),
    })
}

/// What holds `me`, each with the line that ends it.
fn open_holds(s: &State, me: &str, now: DateTime<Utc>) -> Vec<String> {
    use crate::doctor::AgentHold;
    // Its lead's word is asked apart, as it counts also while the caller works.
    let kept = (s.kept(me, now)).map(|(id, b)| AgentHold::Kept { id, b });
    let holds =
        crate::doctor::holds_of(s, me, now).filter(|h| !matches!(h, AgentHold::Kept { .. }));
    let line = |h: AgentHold<'_>| match h {
        AgentHold::Wait(b) => Some(format!(
            "still held: {}; ends with: agent-fleet wait --clear",
            b.what
        )),
        h => still_held(&h),
    };
    holds.chain(kept).filter_map(line).collect()
}

pub(crate) async fn unblock(ctx: &Ctx) -> Result<()> {
    let Cmd::Unblock { blocker, note } = &ctx.cli.cmd else {
        unreachable!()
    };
    let me = ctx.me().await?;
    match named(ctx, &me.id, blocker).await {
        Ok(Named::Open) => {}
        Ok(Named::Ended) => {
            println!("{blocker} has already ended: nothing was written");
            return Ok(());
        }
        Ok(Named::Unknown(holds)) => {
            let yours = match holds.is_empty() {
                true => "nothing holds you now".to_string(),
                false => holds.join("\n"),
            };
            bail!(
                "no open hold is {blocker}, and the log does not say that it ended: nothing was \
                 written\n{yours}"
            );
        }
        Err(e) => eprintln!("agent-fleet: could not check whether {blocker} is open: {e:#}"),
    }
    let e = Envelope::new(
        me,
        &ctx.cli.project,
        Known::BlockerResolved(BlockerResolved { note: note.clone() }),
    );
    ctx.write(e.re(blocker)).await?;
    Ok(())
}

pub(crate) async fn ask(ctx: &Ctx, now: DateTime<Utc>) -> Result<()> {
    ask_with(ctx, now, |q, c, o| async move {
        check_links(&q, c.as_deref(), &o).await
    })
    .await
}

async fn ask_with<F, Fut>(ctx: &Ctx, now: DateTime<Utc>, check: F) -> Result<()>
where
    F: FnOnce(String, Option<String>, Vec<String>) -> Fut,
    Fut: std::future::Future<Output = Result<Option<String>>>,
{
    let Cmd::Ask {
        cmd: sub,
        task,
        question,
        rule,
        why,
        passes,
        new_fact,
        options,
        recommendation,
        context,
        run,
        run_on,
        images,
        lead,
        reference,
        merge_yes,
        heads,
    } = &ctx.cli.cmd
    else {
        unreachable!()
    };
    match sub {
        Some(AskCmd::Ls) => print!("{}", ui::asks(&ctx.state_to_show().await?, now)),
        Some(AskCmd::Show { ask, json }) => {
            let state = ctx.state_to_show().await?;
            let Some(card) = ui::Card::of(&state, ask, now) else {
                bail!(
                    "no question {}: the id is unknown, or it was closed too long ago to be kept",
                    ui::visible(ask)
                );
            };
            match json {
                true => println!("{}", serde_json::to_string_pretty(&card)?),
                false => print!("{}", card.text()),
            }
        }
        Some(AskCmd::Retire { agent, why }) => {
            let state = ctx.state().await?;
            let agent = crate::cli::ctx::resolve_in(&Ok(state.clone()), agent)?;
            // An implementer's questions go to its lead, never to the operator.
            let me = ctx.me().await?.id;
            if let Some(lead) = state.addressee_of(&me) {
                bail!("nothing was raised: tell your lead {lead}, who asks the person");
            }
            // A retire card is the person's, and a card of an agent with no role is the
            // coordinator's (#2714).
            if !state.roles.contains_key(&me) {
                bail!("nothing was raised: {me} has no declared role; tell your lead, who asks");
            }
            if let Some(closes) = crate::idle::replaced_closes(&state, &agent, now) {
                bail!("nothing was raised: {closes}");
            }
            let yes = crate::state::YES;
            if let Some(open) = state.open_retire_card(&agent) {
                println!(
                    "already asked: {open}; once it is answered {yes}: agent-fleet retire {agent} --card {open}"
                );
                return Ok(());
            }
            let body = Known::AskRaised(AskRaised {
                goal_yes: None,
                question: crate::state::retire_question(&agent, state.standing_lead(&agent)),
                options: vec![crate::state::YES.into(), "no".into()],
                context: Some(why.clone()),
                rule: Some("closing an agent by hand".into()),
                why: Some("no agent is retired by hand without your yes".into()),
                cause: None,
                addressee: None,
                passes: vec![],
                merge_yes: None,
                builds: None,
                note_options: vec![],
                not_urgent: false,
                lead: None,
                reference: None,
                recommendation: None,
            });
            let id = ctx.task_event(&ctx.task_id("retire"), body).await?;
            println!(
                "asked: {id}; once it is answered {}: agent-fleet retire {agent} --card {id}",
                crate::state::YES
            );
        }
        Some(AskCmd::Answer {
            ask,
            text,
            rule: own_rule,
            why: own_why,
        }) => {
            // Both are taken before `answer` too, where they are `ask`'s own.
            let (rule, why) = writes::answered_by(
                [rule.as_deref(), own_rule.as_deref()],
                [why.as_deref(), own_why.as_deref()],
            )?;
            let id = ctx.ask_id(ask).await?;
            let me = ctx.me().await?;
            if me.kind != ActorKind::Agent {
                bail!("a person answers on the board");
            }
            let body = Known::AskAnswered(AskAnswered {
                said: None,
                rule,
                why,
                avoidable: None,
                answer: text.trim().into(),
                approve: false,
                approves: None,
                msg: ulid::Ulid::new().to_string(),
            });
            // Not spooled: the hub may refuse it, and the one who answers must hear that.
            let e = Envelope::new(me, &ctx.cli.project, body).re(&id);
            ctx.client()?.write_unspooled(&e).await?;
            println!("answered {id}; its asker is told");
        }
        Some(AskCmd::Mark { ask, decision, .. }) => {
            let events = ctx.client()?.events_of(&asklog::TYPES, None).await?;
            let Some(answer) = asklog::answer_of(&events, ask) else {
                bail!("{ask} has no answer");
            };
            let body = Known::AnswerMarked(AnswerMarked {
                decision: *decision,
            });
            // Not spooled: the hub may refuse it, and the one who marks must hear that.
            let e = Envelope::new(ctx.me().await?, &ctx.cli.project, body).re(answer);
            ctx.client()?.write_unspooled(&e).await?;
            match decision {
                true => println!("marked: {answer} is a decision"),
                false => println!("marked: {answer} is only a question or a comment"),
            }
        }
        Some(AskCmd::Log {
            since,
            json,
            guesses,
        }) => {
            let guesses: Vec<asklog::Guess> = match guesses {
                Some(f) => serde_json::from_slice(
                    &std::fs::read(f).with_context(|| format!("read {}", f.display()))?,
                )
                .with_context(|| format!("{}: not a list of guesses", f.display()))?,
                None => Vec::new(),
            };
            let events = ctx.client()?.events_of(&asklog::TYPES, None).await?;
            let since = since.map(|s| now - chrono::Duration::seconds(s));
            let record = asklog::record(&events, &guesses, since);
            match json {
                true => println!("{}", serde_json::to_string_pretty(&record)?),
                false => print!("{}", asklog::text(&record)),
            }
        }
        Some(AskCmd::Withdraw {
            ask,
            reason,
            answer,
            from_now_on,
        }) => {
            let id = ctx.ask_id(ask).await?;
            let answer = answer.clone();
            let answer = answer.map(cli::chat::words_or_stdin).transpose()?;
            // Said of an answer only: a plain withdrawal says nothing of it.
            let standing = answer.is_some().then_some(*from_now_on);
            let e = Envelope::new(
                ctx.me().await?,
                &ctx.cli.project,
                Known::AskWithdrawn(AskWithdrawn {
                    answer,
                    reason: reason.clone(),
                    standing,
                    quoted: None,
                }),
            );
            if let Err(err) = ctx.write(e.re(&id)).await {
                return Err(match err.downcast_ref::<Refused>() {
                    Some(r) if r.message.contains(hub::WAITS_FOR_PRESS) => {
                        anyhow::anyhow!("{err:#}; {}", answer_on_board(&ctx.cli.instance))
                    }
                    _ => err,
                });
            }
        }
        None => {
            let (Some(task), Some(question)) = (task, question) else {
                bail!("raise an ask: agent-fleet ask <task> <question>");
            };
            let given = |s: &Option<String>| {
                s.as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(String::from)
            };
            let mark = merge_yes.as_ref().map(|option| MergeYes {
                option: option.clone(),
                merges: heads.iter().map(|(_, merge)| merge.clone()).collect(),
            });
            let reference = &(reference.clone()).or_else(|| Some(heads.first()?.0.clone()));
            // An implementer's question goes to its lead, which needs no rule: that says why a
            // decision is the operator's. With no state it is raised for the operator, so
            // that no question is lost.
            let state = ctx.state().await;
            let mut addressee = match &state {
                Ok(s) if passes.is_empty() => s.addressee_of(&ctx.me().await?.id),
                _ => None,
            };
            if mark.is_some()
                && let Some(to) = &addressee
            {
                let to = match to.as_str() {
                    event::COORDINATOR => "the coordinator".to_string(),
                    lead => format!("your lead {lead}"),
                };
                bail!(
                    "nothing was raised: your question goes to {to}, who raises the merge card; leave --merge-yes and --head out"
                );
            }
            let new_fact = match new_fact.as_deref().map(str::trim) {
                Some("") => bail!("--new-fact says what changed"),
                fact => fact,
            };
            // After an "already decided" the next question is for the one above, who finds the
            // decision (#2509). Not a marked merge card: its yes is the operator's alone.
            if let Ok(s) = &state
                && addressee.is_none()
                && passes.is_empty()
                && new_fact.is_none()
                && mark.is_none()
            {
                let me = ctx.me().await?.id;
                let task = ctx.task_id(task);
                if let Some(told) = s.told_it_was_decided(&task, &me, question, now) {
                    addressee = s.next_up(&me, |_| false);
                    match &addressee {
                        Some(to) => eprintln!(
                            "agent-fleet: the operator said of {told} that it was already decided, so this goes to {to} and not to the operator. A new fact: --new-fact '<what changed>'"
                        ),
                        None => bail!(
                            "nothing was raised: the operator said of {told} that it was already decided. Find the decision with `agent-fleet decisions <words>`, in the repository or in the log; to ask again, name what changed with --new-fact '<what changed>'"
                        ),
                    }
                }
            }
            let (mut rule, why) = (given(rule), given(why));
            if addressee.is_none() {
                let on = crate::writers::WRITERS_ON;
                let answers = answers_for(ctx, state.as_ref().ok(), on).await;
                if let Some(row) = rule.as_deref().and_then(|r| answers.leads_row(r)) {
                    bail!("{}", crate::decide::refusal(row));
                }
                let name = rule.as_deref().and_then(crate::decide::taken);
                if name.is_none() || why.is_none() {
                    let unknown = rule.as_deref().filter(|_| name.is_none());
                    let args = std::env::args().skip(1);
                    bail!("{}", without_rule(args, unknown, &answers));
                }
                rule = name.map(String::from);
            }
            let length = question.chars().count();
            if length > hub::MAX_ASK_QUESTION {
                bail!(
                    "the question is {length} characters, at most {}: move the facts to --context and the choices to --option",
                    hub::MAX_ASK_QUESTION
                );
            }
            let machine = run_on.clone().unwrap_or_else(|| ctx.host_name());
            let context = with_fact(context.as_deref(), new_fact);
            let context = with_commands(context.as_deref(), &machine, run)?;
            if let Some(why) = context.as_deref().and_then(wall_of_text) {
                bail!("{why}");
            }
            // Every picture is read and checked before anything is raised.
            let mut pictures = Vec::new();
            for p in images {
                let b = std::fs::read(p).with_context(|| format!("read {}", p.display()))?;
                if hub::image_kind(&b).is_none() || b.len() > hub::MAX_IMAGE_BYTES {
                    bail!(
                        "{}: not a PNG, JPEG, GIF or WebP picture of at most {} MiB",
                        p.display(),
                        hub::MAX_IMAGE_BYTES >> 20
                    );
                }
                pictures.push((p, b));
            }
            if pictures.len() > hub::MAX_ASK_IMAGES {
                bail!("an ask carries at most {} pictures", hub::MAX_ASK_IMAGES);
            }
            if let Ok(s) = &state {
                let card = addressee.is_none() && new_fact.is_none();
                let task = ctx.task_id(task);
                let earlier = look_back(ctx, now, s, &task, question, mark.as_ref(), card).await?;
                if !earlier.is_empty() {
                    eprintln!("Asked or decided before:\n{earlier}");
                }
            }
            let merge_card = crate::state::is_merge_approval(rule.as_deref());
            let merges = match &mark {
                Some(mark) => mark.merges.iter().map(|m| (m.repo.clone(), m.pr)).collect(),
                None => {
                    Vec::from_iter((reference.as_deref()).and_then(|r| crate::state::pr_of(r, "")))
                }
            };
            for (repo, pr) in merges {
                if addressee.is_some() || !merge_card {
                    break;
                }
                let dir = crate::fleet_config::machine_dir(&ctx.cli.instance);
                if let Ok(machine) = crate::merge::machine_config(dir.as_deref(), &repo)
                    && let Some(why) =
                        crate::merge::no_card_here(&crate::forge::program(), &repo, pr, &machine)
                            .await
                {
                    bail!("{why}");
                }
            }
            let context = match check(question.clone(), context.clone(), options.clone()).await? {
                Some(note) => match context {
                    Some(c) if !c.trim().is_empty() => Some(format!("{c}\n\n{note}")),
                    _ => Some(note),
                },
                None => context,
            };
            let lead = match lead {
                Some(l) => Some(crate::cli::ctx::resolve_in(&state, l)?),
                None => None,
            };
            let waits_on = state.as_ref().ok().and_then(|s| {
                addressee.as_ref().map(|to| {
                    let lead = s.recipient(to).map(|l| s.running_now(l));
                    lead.filter(|l| s.agents.contains_key(l))
                        .or_else(|| s.coordinator().map(str::to_string))
                })
            });
            let without_mark = merge_card && addressee.is_none() && mark.is_none();
            let warning = |s: &State, reference: &Option<String>| {
                without_mark.then(|| unmarked(s, reference.as_deref(), question))
            };
            let (lead, reference, warning) = match state {
                Ok(s) => {
                    let me = ctx.me().await?.id;
                    let (lead, reference, fallback) =
                        s.ask_names(&me, &ctx.task_id(task), lead, reference.clone());
                    if fallback {
                        eprintln!(
                            "agent-fleet: no lead is known for this work, so the card names you; name another with --lead <agent>"
                        );
                    }
                    let warning = warning(&s, &reference);
                    (lead, reference, warning)
                }
                // No hub and no replica: the ask is still spooled, with what was given.
                Err(e) => {
                    eprintln!("agent-fleet: the lead is not looked up ({e:#})");
                    let warning = warning(&State::default(), reference);
                    (lead, reference.clone(), warning)
                }
            };
            let body = Known::AskRaised(AskRaised {
                goal_yes: None,
                addressee: addressee.clone(),
                passes: passes.clone(),
                merge_yes: mark.clone(),
                builds: None,
                note_options: vec![],
                not_urgent: false,
                rule,
                why,
                lead,
                reference,
                question: question.clone(),
                options: options.clone(),
                recommendation: recommendation.clone(),
                context,
                cause: None,
            });
            let warn = |id: &str| {
                if let Some(warning) = &warning {
                    eprintln!("agent-fleet: {}", mark_it(id, warning));
                }
            };
            // The hub may refuse a mark, and the asker must hear that now: never spooled.
            if pictures.is_empty() && mark.is_none() {
                let id = ctx.task_event(task, body).await?;
                warn(&id);
                if let Some(to) = waits_on {
                    ring_lead(ctx, to, &id, question, options, recommendation.as_deref()).await?;
                }
                return Ok(());
            }
            let task = ctx.task_id(task);
            let e = Envelope::new(ctx.me().await?, ctx.project_of(&task), body).task(&task);
            let (client, id) = (ctx.client()?, e.id.clone());
            client.write_unspooled(&e).await?;
            println!("ask.raised {id}");
            warn(&id);
            // Only now, so that a refused card costs no older one.
            if let Some(mark) = &mark
                && let Ok(s) = ctx.state().await
            {
                for line in s.older_merge_cards(&ctx.me().await?.id, &id, mark) {
                    eprintln!("agent-fleet: {line}");
                }
            }
            if let Some(to) = waits_on {
                ring_lead(ctx, to, &id, question, options, recommendation.as_deref()).await?;
            }
            // Every picture is tried; the ask stands either way, so raising it again would
            // only make a second one.
            let mut failed = Vec::new();
            for (p, b) in pictures {
                match client.attach_image(&id, b).await {
                    Ok(name) => println!("attached {} as {name}", p.display()),
                    Err(e) => {
                        eprintln!("{}: not attached: {e:#}", p.display());
                        failed.push(p.display().to_string());
                    }
                }
            }
            if !failed.is_empty() {
                bail!(
                    "ask {id} is raised and stays open without {}; do not raise it again (to re-raise with every picture, `agent-fleet ask withdraw {id} --reason <why>` first)",
                    failed.join(", ")
                );
            }
        }
    }
    Ok(())
}

/// `agent-fleet decisions <words>` (#2509).
pub(crate) async fn decisions(ctx: &Ctx, now: DateTime<Utc>) -> Result<()> {
    let Cmd::Decisions { words, json } = &ctx.cli.cmd else {
        unreachable!()
    };
    let words = words.join(" ");
    let found = ctx
        .client()?
        .decisions(&Sought {
            words: &words,
            all: true,
            ..Sought::default()
        })
        .await?;
    if *json {
        println!("{}", serde_json::to_string_pretty(&found)?);
    } else if found.is_empty() {
        println!("no decision holds these words: {words}");
    } else {
        for f in &found {
            print!("{}", ui::found(f, now));
        }
    }
    Ok(())
}

/// The line of a card that says what changed since it was asked (#2509).
fn with_fact(context: Option<&str>, fact: Option<&str>) -> Option<String> {
    let context = context.map(str::trim_end).filter(|c| !c.is_empty());
    match (context, fact) {
        (context, None) => context.map(String::from),
        (None, Some(fact)) => Some(format!("New fact: {fact}")),
        (Some(context), Some(fact)) => Some(format!("New fact: {fact}\n{context}")),
    }
}

/// Why a merge card that marks no yes approves nothing, and the flags that mark it (#2898).
fn unmarked(s: &State, reference: Option<&str>, question: &str) -> (String, String) {
    let (why, head) = match s.merge_named(reference, question) {
        Ok(m) => (
            "a press on the board approves no merge on this card".to_string(),
            format!("{}@{}", s.pr_reference(&m.repo, m.pr), m.head),
        ),
        Err(why) => (
            format!("an answer to this card approves no merge, as {why}"),
            "<owner/repo>#<n>@<full sha>".into(),
        ),
    };
    let flags = crate::state::mark_flags("<the option that is the yes>", &head);
    (why, flags)
}

/// The way on from the unmarked card `id`, in its order: while it is open, the marked one would be
/// a repeat.
fn mark_it(id: &str, (why, flags): &(String, String)) -> String {
    format!(
        "{why}. First withdraw it: agent-fleet ask withdraw {id} --reason \"it marks no yes\". Then ask again with: {flags}"
    )
}

/// Who decides what for the asker's repository. Nothing that is missing stops an ask: with no
/// hub, token or name every row is as it stands or as this computer's file keeps it. `on`: as
/// [`crate::decide::said`] has it; off, nothing is read.
async fn answers_for(ctx: &Ctx, state: Option<&State>, on: bool) -> crate::decide::Answers {
    let Some(client) = on.then(|| ctx.client().ok()).flatten() else {
        return Default::default();
    };
    let machine = crate::fleet_config::machine_dir(&ctx.cli.instance);
    let repos = machine.as_deref().map(crate::fleet_config::registered);
    let repos = repos.and_then(Result::ok).unwrap_or_default();
    let me = match state {
        Some(_) => ctx.me().await.ok().map(|m| m.id),
        None => None,
    };
    let at = state.zip(me.as_deref());
    let at = at.and_then(|(s, me)| crate::broadcast::checkout_of(s, me, &repos));
    crate::decide::asked(&client, machine.as_deref(), at, on).await
}

/// What was asked and answered before on `task` and in like words, for the asker to see; with
/// `card`, for a card to the operator that names no new fact, a repeat is refused (#2509). An
/// answer about other merges or heads than `mark` is shown and stops nothing. A hub that cannot
/// search says so and refuses nothing by it.
async fn look_back(
    ctx: &Ctx,
    now: DateTime<Utc>,
    s: &State,
    task: &str,
    question: &str,
    mark: Option<&MergeYes>,
    card: bool,
) -> Result<String> {
    let me = ctx.me().await?.id;
    let sought = Sought {
        words: question,
        task: Some(task),
        asker: Some(&me),
        all: false,
    };
    let found = match ctx.client()?.decisions(&sought).await {
        Ok(found) => found,
        Err(e) => {
            eprintln!("agent-fleet: earlier decisions are not searched ({e:#})");
            Vec::new()
        }
    };
    let mut earlier = String::new();
    // What the state has of this task and the book does not: open and unanswered ones.
    let here = s.renamed_to(task).map_or(task, String::as_str);
    let mut of_task: Vec<_> = s
        .asks
        .iter()
        .filter(|(id, a)| {
            (a.ask().task.as_deref())
                .is_some_and(|t| s.renamed_to(t).map_or(t, String::as_str) == here)
                && !found.iter().any(|f| f.ask.as_deref() == Some(id.as_str()))
        })
        .collect();
    of_task.sort_by_key(|(_, a)| a.ask().since);
    for (id, a) in of_task {
        let became = s.closed_how(id).unwrap_or_else(|| "is open".into());
        earlier.push_str(&format!(
            "  {id} {}: \"{}\" {}\n",
            ui::ago(now, a.ask().since),
            ui::visible(&a.ask().question),
            ui::visible(&became),
        ));
    }
    for f in &found {
        earlier.push_str(&ui::found(f, now));
    }
    if !card {
        return Ok(earlier);
    }
    let why = if let Some((id, open)) = s.repeated_card(task, &me, question, mark, now) {
        Some(match open {
            true => {
                // A marked card is a repeat of one on any task: the asker's own lacks it.
                let now_of = |t: &str| s.renamed_to(t).map_or(t, String::as_str).to_string();
                let other = s.asks.get(id).and_then(|a| a.ask().task.as_deref());
                let other = other.map(now_of).filter(|t| *t != now_of(task));
                let on = other.map(|t| format!(", on {t}")).unwrap_or_default();
                format!("this question is still open on the board ({id}{on})")
            }
            false => format!("{task} had an answered card within the last hour ({id})"),
        })
    } else {
        found
            .iter()
            .find(|f| {
                f.whose != "agent"
                    && f.question
                        .as_deref()
                        .is_some_and(|q| search::same_question(q, question))
                    && !(f.ask.as_deref()).is_some_and(|id| s.asks_other_merges(id, mark))
            })
            .map(|f| format!("this question was answered before ({})", f.id))
    };
    if let Some(why) = why {
        bail!(
            "nothing was raised: {why}. Act on what was answered:\n\n{earlier}\nIf something changed since, say what: --new-fact '<what changed>'"
        );
    }
    Ok(earlier)
}

/// Tells whoever a new question waits on (#1750), and the asker whom that is.
async fn ring_lead(
    ctx: &Ctx,
    to: Option<String>,
    id: &str,
    question: &str,
    options: &[String],
    recommendation: Option<&str>,
) -> Result<()> {
    let Some(to) = to else {
        println!("no lead or coordinator is up: the operator sees it");
        return Ok(());
    };
    let mut text = question.to_string();
    if !options.is_empty() {
        text = format!("{text} Options: {}.", options.join(" | "));
    }
    if let Some(r) = recommendation {
        text = format!("{text} Recommended: {r}.");
    }
    let body = Known::MsgSent(MsgSent {
        to: to.clone(),
        kind: "ASK".into(),
        reference: id.into(),
        text: format!("{text} {}", crate::state::how_to_answer(id)),
        closes: Vec::new(),
        group: None,
        answer_by: None,
    });
    ctx.write(Envelope::new(ctx.me().await?, &ctx.cli.project, body))
        .await?;
    println!("sent to {to}: it answers or passes it on");
    Ok(())
}

/// The way on from a card that waits for a press (#2173): the hub does not know the instance
/// this command names it by.
fn answer_on_board(instance: &str) -> String {
    let flag = match instance {
        crate::client::DEFAULT_INSTANCE => String::new(),
        name => format!(" --instance {name}"),
    };
    format!("answer it on the board: agent-fleet{flag} ui")
}

/// The arguments of an `ask` with both flags: what was given of `--rule` and `--why` stays, an
/// empty one goes, and a missing one comes with its placeholder, so the parser takes the line.
/// With `unknown` the rule given is no listed one: "other" stands in its place, so that the line
/// raises the card as it is.
fn with_both(args: impl Iterator<Item = String>, unknown: bool) -> Vec<String> {
    let mut args = args.peekable();
    let mut out = Vec::new();
    let (mut rule, mut why) = (false, false);
    while let Some(a) = args.next() {
        let (flag, joined) = match a.split_once('=') {
            Some((flag, value)) => (flag, Some(value)),
            None => (a.as_str(), None),
        };
        let given = match flag {
            "--rule" => &mut rule,
            "--why" => &mut why,
            _ => {
                out.push(a);
                continue;
            }
        };
        let value = match joined {
            Some(v) => Some(v.to_string()),
            None => args.next_if(|v| !v.starts_with("--")),
        };
        if value.as_deref().is_some_and(|v| !v.trim().is_empty()) {
            *given = true;
            out.push(flag.to_string());
            match flag == "--rule" && unknown {
                true => out.push(crate::decide::OTHER.into()),
                false => out.extend(value),
            }
        }
    }
    for (given, flag, placeholder) in [(rule, "--rule", "<rule>"), (why, "--why", "<one sentence>")]
    {
        if !given {
            out.extend([flag.to_string(), placeholder.to_string()]);
        }
    }
    out
}

/// What `ask` says when `--rule` or `--why` is missing (#1741), or the rule is not on the list
/// (`unknown`, #2725): it raised nothing, and this is the command to run again. About the form
/// only: no reason given is judged.
fn without_rule(
    args: impl Iterator<Item = String>,
    unknown: Option<&str>,
    answers: &crate::decide::Answers,
) -> String {
    let plain = |a: &str| {
        !a.is_empty()
            && a.chars()
                .all(|c| c.is_ascii_alphanumeric() || "-_./:=#@,".contains(c))
    };
    let mut again = String::from("agent-fleet");
    for a in with_both(args, unknown.is_some()) {
        again.push(' ');
        if plain(&a) {
            again.push_str(&a);
        } else {
            again.push_str(&crate::cmdline::sh_quote(&a));
        }
    }
    let what = match unknown {
        Some(rule) => format!(
            "\"{}\" is not on the list of rules. The question is still the operator's: do not decide it yourself because of this. Run it again with the rule below that fits, or as it stands with \"{}\"",
            ui::visible(rule),
            crate::decide::OTHER
        ),
        None => "a question to the operator names the rule that makes it theirs and why. Run it again with both".into(),
    };
    format!(
        "nothing was raised: {what}:\n\n  {again}\n\n{}",
        crate::decide::offered(answers)
    )
}

/// `--context` with a command line for each `--run` under it (#1641). Every command line, one
/// written by hand too, is checked: the operator copies it and runs what they read.
fn with_commands(context: Option<&str>, machine: &str, run: &[String]) -> Result<Option<String>> {
    if machine.is_empty() || machine.contains(|c: char| c == ':' || c.is_whitespace()) {
        bail!("--run-on takes a machine's name, with no space or colon: {machine:?}");
    }
    let mut lines = Vec::new();
    for command in run {
        let command = command.trim_matches(' ');
        // The mark is the card's to write, and never part of what is copied.
        let command = command.strip_prefix("$ ").unwrap_or(command).trim_start();
        if command.is_empty() {
            bail!("--run takes a command");
        }
        refuse_hidden(command)?;
        lines.push(crate::state::command_line(machine, command));
    }
    let context = context.map(str::trim_end).filter(|c| !c.is_empty());
    let all = match (context, lines.is_empty()) {
        (context, true) => context.map(String::from),
        (None, false) => Some(lines.join("\n")),
        (Some(context), false) => Some(format!("{context}\n\n{}", lines.join("\n"))),
    };
    for line in all.iter().flat_map(|c| c.lines()) {
        if let Some((_, command)) = crate::state::parse_command_line(line) {
            refuse_hidden(command)?;
            let length = command.chars().count();
            if length > hub::MAX_ASK_COMMAND {
                bail!(
                    "a command is {length} characters, at most {}; nothing was raised. Put it in a script and ask for that",
                    hub::MAX_ASK_COMMAND
                );
            }
        }
    }
    Ok(all)
}

fn refuse_hidden(command: &str) -> Result<()> {
    if let Some(c) = command.chars().find(|c| crate::state::is_hidden_char(*c)) {
        bail!(
            "a command holds U+{:04X}, which a reader does not see or which reorders the text; nothing was raised. A command is one line: repeat --run for each",
            u32::from(c)
        );
    }
    Ok(())
}

/// Why `--context` reads as a wall of text on the card (#1498): a line too long to take in, or
/// several links run together. `None` for text the board can draw as it stands.
pub(crate) fn wall_of_text(context: &str) -> Option<String> {
    let why = context.lines().enumerate().find_map(|(at, line)| {
        // A command has its own limit, and is no list of links.
        if crate::state::parse_command_line(line).is_some() {
            return None;
        }
        let (mut length, mut links) = (0, 0);
        // A link runs to the next space, quote or angle bracket, as the board reads it.
        for piece in line
            .trim()
            .split_inclusive(|c: char| c.is_whitespace() || "<>\"'".contains(c))
        {
            let url = ["https://", "http://"]
                .iter()
                .filter_map(|scheme| piece.find(scheme))
                .min();
            match url {
                Some(start) => {
                    links += 1;
                    let end =
                        piece.trim_end_matches(|c: char| c.is_whitespace() || "<>\"'".contains(c));
                    length += piece[..start].chars().count() + piece[end.len()..].chars().count();
                }
                None => length += piece.chars().count(),
            }
        }
        let line = at + 1;
        if length > hub::MAX_ASK_CONTEXT_LINE {
            Some(format!(
                "--context line {line} is {length} characters without its links, at most {}",
                hub::MAX_ASK_CONTEXT_LINE
            ))
        } else if links > hub::MAX_ASK_LINE_LINKS {
            Some(format!(
                "--context line {line} has {links} links, at most {}",
                hub::MAX_ASK_LINE_LINKS
            ))
        } else {
            None
        }
    })?;
    Some(format!(
        "{why}; nothing was raised. Write one item per line with \"- \", the link inside its item, \
         and the consequence on a last line of its own (real line breaks, not \\n):\n\n{}",
        hub::ASK_CONTEXT_EXAMPLE
    ))
}

/// Per-link budget for `ask` link checks (#2351); links run concurrently, so the whole check
/// finishes within a few seconds.
const LINK_CHECK_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(6);
const LINK_REQUEST_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(3);
const LINKS_UNCHECKED_NOTE: &str = "Note: links were not checked (network unreachable).";
const LINKS_TIMED_OUT_NOTE: &str = "Note: links were not checked (timed out).";
const LINKS_SIGN_IN_NOTE: &str = "Note: some links require sign-in and were not checked.";
const LINKS_RATE_LIMITED_NOTE: &str = "Note: some links were rate-limited and were not checked.";

#[derive(Debug, PartialEq, Eq)]
enum LinkOutcome {
    Ok,
    Dead(String),
    NeedsSignIn,
    RateLimited,
    NoNetwork,
    DnsFailed(String),
    TimedOut,
}

/// Every distinct http(s) link in a card's question, context (outside command lines and backticks)
/// and options that `ask` should check (#2351). Local paths and `claude.ai` links are skipped.
fn links_to_check(question: &str, context: Option<&str>, options: &[String]) -> Vec<String> {
    let mut urls = Vec::new();
    push_links(question, &mut urls);
    if let Some(context) = context {
        for line in context.lines() {
            if crate::state::parse_command_line(line).is_none() {
                push_links(line, &mut urls);
            }
        }
    }
    for option in options {
        push_links(option, &mut urls);
    }
    urls
}

fn push_links(s: &str, out: &mut Vec<String>) {
    let mut i = 0;
    while i < s.len() {
        if s.as_bytes()[i] == b'`' {
            if let Some(close) = s[i + 1..].find('`')
                && close > 0
            {
                i += 1 + close + 1;
                continue;
            }
            i += 1;
            continue;
        }
        let rest = &s[i..];
        let scheme_len = if rest
            .as_bytes()
            .get(..8)
            .is_some_and(|b| b.eq_ignore_ascii_case(b"https://"))
        {
            Some(8)
        } else if rest
            .as_bytes()
            .get(..7)
            .is_some_and(|b| b.eq_ignore_ascii_case(b"http://"))
        {
            Some(7)
        } else {
            None
        };
        let Some(scheme_len) = scheme_len else {
            i += rest.chars().next().map_or(1, char::len_utf8);
            continue;
        };
        let mut end = scheme_len;
        while end < rest.len() {
            let c = rest[end..].chars().next().unwrap();
            if c.is_whitespace() || "<>\"'`)".contains(c) {
                break;
            }
            if c == '(' {
                let inner = &rest[end + 1..];
                if let Some(close) =
                    inner.find(|ch: char| ch.is_whitespace() || "<>\"'`()".contains(ch))
                    && inner.as_bytes()[close] == b')'
                {
                    end += 1 + close + 1;
                    continue;
                }
                break;
            }
            end += c.len_utf8();
        }
        let url = rest[..end].trim_end_matches(|c: char| ".,;:!?]}".contains(c));
        if url.len() > scheme_len && !skip_link(url) && !out.iter().any(|u| u == url) {
            out.push(url.to_string());
        }
        i += end;
    }
}

fn skip_link(url: &str) -> bool {
    let Ok(parsed) = reqwest::Url::parse(url) else {
        return false;
    };
    parsed.host_str().is_some_and(|host| {
        host.eq_ignore_ascii_case("claude.ai") || host.to_ascii_lowercase().ends_with(".claude.ai")
    })
}

fn is_github_url(url: &str) -> bool {
    reqwest::Url::parse(url).ok().is_some_and(|u| {
        u.host_str().is_some_and(|h| {
            h.eq_ignore_ascii_case("github.com") || h.eq_ignore_ascii_case("www.github.com")
        })
    })
}

fn is_loopback_url(url: &str) -> bool {
    let Ok(parsed) = reqwest::Url::parse(url) else {
        return false;
    };
    let Some(host) = parsed.host_str() else {
        return false;
    };
    if host.eq_ignore_ascii_case("localhost") {
        return true;
    }
    let bare = host.trim_start_matches('[').trim_end_matches(']');
    bare.parse::<std::net::IpAddr>()
        .is_ok_and(|ip| ip.is_loopback())
}

fn net_error_of(err: &reqwest::Error) -> crate::platform::NetError {
    let mut cur: Option<&(dyn std::error::Error + 'static)> = Some(err);
    let mut saw_dns = false;
    while let Some(e) = cur {
        if let Some(io) = e.downcast_ref::<std::io::Error>() {
            match crate::platform::classify_net_error(io) {
                crate::platform::NetError::NoNetwork => {
                    return crate::platform::NetError::NoNetwork;
                }
                crate::platform::NetError::DnsLookup => saw_dns = true,
                crate::platform::NetError::Other => {}
            }
        }
        cur = e.source();
    }
    if saw_dns {
        crate::platform::NetError::DnsLookup
    } else {
        crate::platform::NetError::Other
    }
}

fn classify_reqwest_error(err: &reqwest::Error) -> LinkOutcome {
    let net = net_error_of(err);
    if net == crate::platform::NetError::NoNetwork {
        return LinkOutcome::NoNetwork;
    }
    if err.is_timeout() {
        return LinkOutcome::TimedOut;
    }
    let mut root: &dyn std::error::Error = err;
    while let Some(s) = root.source() {
        root = s;
    }
    let why = root.to_string();
    if net == crate::platform::NetError::DnsLookup {
        LinkOutcome::DnsFailed(why)
    } else {
        LinkOutcome::Dead(why)
    }
}

async fn classify_http_status<G, GFut>(
    url: &str,
    status: reqwest::StatusCode,
    gh_check: G,
) -> LinkOutcome
where
    G: FnOnce(String) -> GFut,
    GFut: std::future::Future<Output = crate::forge::LinkCheck>,
{
    if !status.is_client_error() && !status.is_server_error() {
        return LinkOutcome::Ok;
    }
    if matches!(
        status,
        reqwest::StatusCode::UNAUTHORIZED | reqwest::StatusCode::FORBIDDEN
    ) {
        if is_github_url(url)
            && matches!(
                gh_check(url.to_string()).await,
                crate::forge::LinkCheck::Exists
            )
        {
            return LinkOutcome::Ok;
        }
        return LinkOutcome::NeedsSignIn;
    }
    if status == reqwest::StatusCode::TOO_MANY_REQUESTS {
        return LinkOutcome::RateLimited;
    }
    if status == reqwest::StatusCode::NOT_FOUND && is_github_url(url) {
        return match gh_check(url.to_string()).await {
            crate::forge::LinkCheck::Exists => LinkOutcome::Ok,
            crate::forge::LinkCheck::Missing(why) => LinkOutcome::Dead(why),
            crate::forge::LinkCheck::Unknown | crate::forge::LinkCheck::Offline => {
                LinkOutcome::NeedsSignIn
            }
        };
    }
    LinkOutcome::Dead(format!("HTTP {status}"))
}

async fn probe_link(client: &reqwest::Client, url: &str) -> LinkOutcome {
    if let Err(err) = reqwest::Url::parse(url) {
        return LinkOutcome::Dead(format!("invalid URL: {err}"));
    }
    match client.head(url).send().await {
        Ok(resp) => {
            let status = resp.status();
            drop(resp);
            if !status.is_client_error() && !status.is_server_error() {
                return LinkOutcome::Ok;
            }
        }
        Err(err)
            if err.is_timeout()
                || err.is_connect()
                || net_error_of(&err) != crate::platform::NetError::Other =>
        {
            return classify_reqwest_error(&err);
        }
        Err(_) => {}
    }
    match client.get(url).send().await {
        Ok(resp) => {
            let status = resp.status();
            drop(resp);
            classify_http_status(url, status, |u| async move {
                crate::forge::check_github_link(&u, LINK_REQUEST_TIMEOUT).await
            })
            .await
        }
        Err(err) => classify_reqwest_error(&err),
    }
}

async fn probe_link_timed(client: &reqwest::Client, url: &str) -> LinkOutcome {
    match tokio::time::timeout(LINK_CHECK_TIMEOUT, probe_link(client, url)).await {
        Ok(outcome) => outcome,
        Err(_) => LinkOutcome::TimedOut,
    }
}

/// Looks names up on a thread of its own: the runtime waits for its blocking threads when it is
/// dropped, so a resolver that does not answer would hold `ask` far past the check's limit.
struct DetachedDns;

impl reqwest::dns::Resolve for DetachedDns {
    fn resolve(&self, name: reqwest::dns::Name) -> reqwest::dns::Resolving {
        let (tx, rx) = tokio::sync::oneshot::channel();
        std::thread::spawn(move || {
            // Nobody listens any more when the check has given up.
            let _ = tx.send(std::net::ToSocketAddrs::to_socket_addrs(&(
                name.as_str(),
                0,
            )));
        });
        Box::pin(async move {
            let addrs: reqwest::dns::Addrs = Box::new(rx.await??);
            Ok(addrs)
        })
    }
}

async fn check_links(
    question: &str,
    context: Option<&str>,
    options: &[String],
) -> Result<Option<String>> {
    let urls = links_to_check(question, context, options);
    if urls.is_empty() {
        return Ok(None);
    }
    let client = reqwest::Client::builder()
        .user_agent(concat!("agent-fleet/", env!("CARGO_PKG_VERSION")))
        .dns_resolver(std::sync::Arc::new(DetachedDns))
        .connect_timeout(LINK_REQUEST_TIMEOUT)
        .timeout(LINK_REQUEST_TIMEOUT)
        .build()
        .context("build HTTP client for link check")?;
    check_links_with(
        urls,
        |url| {
            let client = client.clone();
            async move { probe_link_timed(&client, &url).await }
        },
        crate::platform::has_network_route,
    )
    .await
}

/// The way out for a link that is right and that only this machine cannot reach.
const LINKS_ONLY_OPERATOR: &str =
    "Put a link only the operator can open in `backticks` and say where it opens.";

async fn check_links_with<F, Fut>(
    urls: Vec<String>,
    probe: F,
    has_route: impl FnOnce() -> Option<bool>,
) -> Result<Option<String>>
where
    F: Fn(String) -> Fut,
    Fut: std::future::Future<Output = LinkOutcome>,
{
    if urls.is_empty() {
        return Ok(None);
    }
    let results = futures_util::future::join_all(urls.into_iter().map(|url| {
        let fut = probe(url.clone());
        async move { (url, fut.await) }
    }))
    .await;
    let any_remote_answered = results.iter().any(|(url, outcome)| {
        !is_loopback_url(url)
            && matches!(
                outcome,
                LinkOutcome::Ok | LinkOutcome::NeedsSignIn | LinkOutcome::RateLimited
            )
    });
    let mut dead = Vec::new();
    let mut dns_failed = Vec::new();
    let mut no_network = false;
    let mut timed_out = false;
    let mut needs_sign_in = false;
    let mut rate_limited = false;
    for (url, outcome) in results {
        match outcome {
            LinkOutcome::Ok => {}
            LinkOutcome::Dead(why) => dead.push((url, why)),
            LinkOutcome::NeedsSignIn => needs_sign_in = true,
            LinkOutcome::RateLimited => rate_limited = true,
            LinkOutcome::NoNetwork => no_network = true,
            LinkOutcome::DnsFailed(why) => dns_failed.push((url, why)),
            LinkOutcome::TimedOut => {
                if is_loopback_url(&url) || any_remote_answered {
                    dead.push((url, "timed out".into()));
                } else {
                    timed_out = true;
                }
            }
        }
    }
    if !dns_failed.is_empty() {
        if any_remote_answered || has_route() == Some(true) {
            dead.extend(dns_failed);
        } else {
            no_network = true;
        }
    }
    if !dead.is_empty() {
        if dead.len() == 1 {
            let (url, why) = &dead[0];
            bail!("nothing was raised: link did not open: {url} ({why})\n{LINKS_ONLY_OPERATOR}");
        }
        let list = dead
            .iter()
            .map(|(url, why)| format!("- {url} ({why})"))
            .collect::<Vec<_>>()
            .join("\n");
        bail!("nothing was raised: links did not open:\n{list}\n{LINKS_ONLY_OPERATOR}");
    }
    let mut notes = Vec::new();
    if no_network {
        notes.push(LINKS_UNCHECKED_NOTE);
    }
    if timed_out {
        notes.push(LINKS_TIMED_OUT_NOTE);
    }
    if needs_sign_in {
        notes.push(LINKS_SIGN_IN_NOTE);
    }
    if rate_limited {
        notes.push(LINKS_RATE_LIMITED_NOTE);
    }
    Ok((!notes.is_empty()).then(|| notes.join("\n")))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// #2446: `wait --clear` ends the caller's own wait alone, and says what else holds it.
    #[test]
    fn wait_clear_says_what_still_holds() {
        let at = "2026-12-27T07:46:00Z".parse().unwrap();
        let blocker = crate::state::Blocker {
            agent: None,
            task: Some("task:r/1".into()),
            what: "tree not closed".into(),
            owner: None,
            unblocks_when: None,
            wake_at: None,
            pid: None,
            started: None,
            by: "agent:h/s/a".into(),
            since: at,
            woken: None,
        };
        let say = |h| super::still_held(&h);
        assert_eq!(
            say(crate::doctor::AgentHold::Blocker {
                id: "01B",
                task: "task:r/1",
                b: &blocker
            })
            .unwrap(),
            "still held: task:r/1: tree not closed (set by agent:h/s/a, since 27 Dec 07:46Z); \
             ends with: agent-fleet unblock 01B"
        );
        assert!(
            say(crate::doctor::AgentHold::Dep {
                task: "task:r/1",
                dep: "task:r/2"
            })
            .unwrap()
            .contains("waits for task:r/2")
        );
        assert_eq!(say(crate::doctor::AgentHold::Wait(&blocker)), None);
    }

    #[test]
    fn the_way_on_from_a_refused_chat_answer_names_a_named_fleet() {
        assert_eq!(
            answer_on_board("default"),
            "answer it on the board: agent-fleet ui"
        );
        assert_eq!(
            answer_on_board("work"),
            "answer it on the board: agent-fleet --instance work ui"
        );
    }

    /// #1741: the command to run again is one the parser takes, whatever was given of the two
    /// flags.
    #[test]
    fn the_command_to_run_again_parses_with_each_flag_once() {
        let base = ["ask", "task:p/1", "q", "--option", "a"];
        for given in [
            &[][..],
            &["--rule", "money"],
            &["--why", "w"],
            &["--rule", "", "--why", "w"],
            &["--rule= ", "--why=w"],
            &["--rule", "--why", "w"],
        ] {
            let args = base.iter().chain(given).map(|a| a.to_string());
            let again = with_both(args, false);
            let line = std::iter::once("agent-fleet".to_string()).chain(again.clone());
            let cli = Cli::try_parse_from(line).unwrap_or_else(|e| panic!("{again:?}: {e}"));
            let Cmd::Ask {
                rule, why, options, ..
            } = cli.cmd
            else {
                panic!("{again:?}");
            };
            assert!(rule.is_some_and(|r| !r.trim().is_empty()), "{again:?}");
            assert!(why.is_some_and(|w| !w.trim().is_empty()), "{again:?}");
            assert_eq!(options, ["a"]);
        }
    }

    /// #2725: a rule that is not on the list raises nothing and costs one more command; an agent's
    /// question to its lead, and what an older program writes, are taken with any name.
    #[tokio::test]
    async fn a_rule_not_on_the_list_costs_one_more_command() {
        use crate::event::{AgentRole, AgentUp, Level};

        const ROOT: &str = "agent:h/s/root";
        const LEAD: &str = "agent:h/s/lead";
        const WORKER: &str = "agent:h/s/worker";
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().join("data");
        std::fs::create_dir_all(&data).unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let h = hub::Hub::new(Store::open(&data.join("hub.db")).unwrap()).unwrap();
        let app = hub::router(h, "tok".into());
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let token = dir.path().join("token");
        std::fs::write(&token, "tok").unwrap();
        let client = Client::new(&base, "tok".into(), data.join("spool.jsonl"));
        let by = |kind, id: &str, body: Known| {
            let id = id.to_string();
            Envelope::new(Actor { kind, id }, "r", body)
        };
        for (agent, level, lead) in [
            (ROOT, Level::RootCoordinator, None),
            (LEAD, Level::DomainLead, Some(ROOT)),
            (WORKER, Level::Implementer, Some(LEAD)),
        ] {
            let up = Known::AgentUp(AgentUp {
                agent: agent.into(),
                host: "h".into(),
                kind: None,
                state: AgentState::Idle,
                pane: None,
            });
            let role = Known::AgentRole(AgentRole {
                agent: agent.into(),
                level: Some(level),
                lead: lead.map(Into::into),
                domain: None,
            });
            for body in [up, role] {
                let e = by(ActorKind::Host, "host:h", body);
                client.write_unspooled(&e).await.unwrap();
            }
        }
        let args = |me: &str, question: &str, rule: &str| {
            let mut args = vec!["--hub", &base, "--token-file", token.to_str().unwrap()];
            args.extend(["--as", me, "--project", "r", "ask", "task:r/1", question]);
            args.extend(["--rule", rule, "--why", "w", "--option", "a"]);
            args.into_iter().map(String::from).collect::<Vec<_>>()
        };
        let run = |args: Vec<String>| {
            let line = std::iter::once("agent-fleet".to_string()).chain(args);
            let ctx = Ctx {
                cli: Cli::try_parse_from(line).unwrap(),
                paths: Paths { dir: data.clone() },
            };
            async move { ask_with(&ctx, Utc::now(), |_, _, _| async { Ok(None) }).await }
        };
        let raised = || async {
            let events = client.all_events().await.unwrap();
            let asks = events.into_iter().filter_map(|e| match e.body {
                Body::Known(Known::AskRaised(a)) => Some((a.addressee, a.rule)),
                _ => None,
            });
            asks.collect::<Vec<_>>()
        };

        // Refused twice, the question is still the operator's, and nothing was raised.
        for unknown in ["weakening a guard", "what users see"] {
            let said = run(args(LEAD, "Go on?", unknown)).await.unwrap_err();
            let said = said.to_string();
            assert!(said.contains(&format!("\"{unknown}\" is not on")), "{said}");
            for part in [
                "nothing was raised",
                "do not decide it yourself",
                "\n  money: ",
                "\n  other: ",
                "take the stricter",
            ] {
                assert!(said.contains(part), "{part}: {said}");
            }
        }
        assert!(raised().await.is_empty());
        // The printed command, run as it stands.
        let first = args(LEAD, "Go on?", "weakening a guard");
        let answers = crate::decide::Answers::default();
        let printed = without_rule(first.clone().into_iter(), Some("x"), &answers);
        assert!(printed.contains(" --rule other --why w "), "{printed}");
        run(with_both(first.into_iter(), true)).await.unwrap();
        // A listed one goes on the card as the list writes it.
        run(args(LEAD, "This look?", " Product Choice "))
            .await
            .unwrap();
        // An implementer's question is for its lead: no list.
        run(args(WORKER, "Which file?", "scope of work"))
            .await
            .unwrap();
        let rule = |r: &str| Some(r.to_string());
        assert_eq!(
            raised().await,
            [
                (None, rule("other")),
                (None, rule("product choice")),
                (Some(LEAD.into()), rule("scope of work")),
            ]
        );

        // An older program elsewhere writes its own name: the card comes up, and waits for a press.
        let old = serde_json::json!({ "question": "Old?", "rule": "weakening a guard" });
        let old = Known::AskRaised(serde_json::from_value(old).unwrap());
        let old = by(ActorKind::Agent, LEAD, old).task("task:r/2");
        client.write_unspooled(&old).await.unwrap();
        let state = State::fold(&client.all_events().await.unwrap());
        let card = state.inbox().into_iter().find(|i| i.id == old.id).unwrap();
        assert_eq!(card.ask.rule, rule("weakening a guard"));
        assert!(state.needs_press(ROOT, &old.id));
        server.abort();
    }

    /// #3339: `unblock` says that it ended a hold only when it did. A hold that a restart dropped
    /// and that came back under another id is still open; the old id is refused.
    #[tokio::test]
    async fn unblock_of_an_id_that_is_not_open_does_not_say_it_worked() {
        const ME: &str = "agent:h/s/worker";
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().join("data");
        std::fs::create_dir_all(&data).unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let h = hub::Hub::new(Store::open(&data.join("hub.db")).unwrap()).unwrap();
        let app = hub::router(h, "tok".into());
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let token = dir.path().join("token");
        std::fs::write(&token, "tok").unwrap();
        let client = Client::new(&base, "tok".into(), data.join("spool.jsonl"));
        let host = |body: Known| {
            let actor = Actor {
                kind: ActorKind::Host,
                id: "host:h".into(),
            };
            Envelope::new(actor, "r", body)
        };
        let up = || {
            host(Known::AgentUp(crate::event::AgentUp {
                agent: ME.into(),
                host: "h".into(),
                kind: None,
                state: AgentState::Idle,
                pane: None,
            }))
        };
        // A task is given to the hub or not at all; a restart gives it back on its last try.
        let give = async || {
            let state = client.state().await.unwrap();
            let mut e = host(Known::TaskAssigned(TaskAssigned {
                agent: ME.into(),
                lead: None,
                expect: None,
            }))
            .task("task:r/1");
            let last = state.tasks.get("task:r/1").and_then(|t| t.attempt());
            e.re = last.map(str::to_string);
            client.write_exclusive(&e).await.unwrap();
        };
        let hold = || {
            let actor = Actor {
                kind: ActorKind::Agent,
                id: ME.into(),
            };
            let body = Known::BlockerRaised(BlockerRaised {
                agent: None,
                what: "the release".into(),
                owner: None,
                unblocks_when: None,
                wake_at: None,
                pid: None,
                started: None,
            });
            Envelope::new(actor, "r", body).task("task:r/1")
        };
        let write = async |e: Envelope<Known>| {
            client.write_unspooled(&e).await.unwrap();
            e.id
        };
        let unblock = async |hub: &str, id: &str| {
            let mut args = vec!["agent-fleet", "--hub", hub, "--token-file"];
            args.push(token.to_str().unwrap());
            args.extend(["--as", ME, "--project", "r", "unblock", id]);
            let ctx = Ctx {
                cli: Cli::try_parse_from(args).unwrap(),
                paths: Paths { dir: data.clone() },
            };
            super::unblock(&ctx).await
        };
        let ended = async || {
            let events = client.all_events().await.unwrap();
            let ended = events
                .iter()
                .filter(|e| matches!(e.body, Body::Known(Known::BlockerResolved(_))));
            ended.count()
        };
        write(up()).await;
        give().await;
        let first = write(hold()).await;

        // A restart: the hold goes with the agent, and comes back under another id.
        write(host(Known::AgentDown(crate::event::AgentDown {
            agent: ME.into(),
            reason: Some("gone from herdr".into()),
            session: None,
        })))
        .await;
        write(up()).await;
        give().await;
        let again = write(hold()).await;
        assert!(!client.state().await.unwrap().blockers.contains_key(&first));

        for id in [first.as_str(), "01NOBODYKNOWSTHISONE000000"] {
            let why = unblock(&base, id).await.expect_err(id).to_string();
            let line = format!("agent-fleet unblock {again}");
            assert!(why.contains(&line), "{why}");
        }
        assert_eq!(ended().await, 0, "a refusal writes nothing");

        unblock(&base, &again).await.unwrap();
        assert!(client.state().await.unwrap().blockers.is_empty());
        unblock(&base, &again).await.unwrap();
        assert_eq!(ended().await, 1, "a repeat writes nothing");

        // With no hub the event waits in the spool, as ever.
        unblock("http://127.0.0.1:1", &first).await.unwrap();
        let spooled = std::fs::read_to_string(data.join("spool.jsonl")).unwrap();
        assert!(spooled.contains(&first), "{spooled}");
        server.abort();
    }

    /// #2509: the sequence of 26 Dec replayed. The repeats are refused with the earlier answers,
    /// the card after "already decided" goes to the lead above, and `decisions` finds the first
    /// answer.
    #[tokio::test]
    async fn a_repeated_card_is_refused_or_goes_to_the_lead() {
        use crate::event::{AgentRole, AgentUp, Level};

        const ME: &str = "agent:h/s/lead";
        const ROOT: &str = "agent:h/s/root";
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().join("data");
        std::fs::create_dir_all(&data).unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let mut h = hub::Hub::new(Store::open(&data.join("hub.db")).unwrap()).unwrap();
        h.read_book();
        let app = hub::router(h, "tok".into());
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let token = dir.path().join("token");
        std::fs::write(&token, "tok").unwrap();
        let client = Client::new(&base, "tok".into(), data.join("spool.jsonl"));
        let host = |body: Known| {
            let actor = Actor {
                kind: ActorKind::Host,
                id: "host:h".into(),
            };
            Envelope::new(actor, "r", body)
        };
        for (agent, level, lead) in [
            (ROOT, Level::RootCoordinator, None),
            (ME, Level::DomainLead, Some(ROOT)),
        ] {
            client
                .write_unspooled(&host(Known::AgentUp(AgentUp {
                    agent: agent.into(),
                    host: "h".into(),
                    kind: None,
                    state: AgentState::Idle,
                    pane: None,
                })))
                .await
                .unwrap();
            client
                .write_unspooled(&host(Known::AgentRole(AgentRole {
                    agent: agent.into(),
                    level: Some(level),
                    lead: lead.map(Into::into),
                    domain: None,
                })))
                .await
                .unwrap();
        }
        let ask = |question: &'static str, extra: &[&'static str]| {
            let mut args = vec!["agent-fleet", "--hub", &base, "--token-file"];
            args.push(token.to_str().unwrap());
            args.extend(["--as", ME, "--project", "r", "ask", "task:r/1", question]);
            args.extend(["--rule", "access or login", "--why", "An account."]);
            args.extend(extra);
            let ctx = Ctx {
                cli: Cli::try_parse_from(args).unwrap(),
                paths: Paths { dir: data.clone() },
            };
            async move { ask_with(&ctx, Utc::now(), |_, _, _| async { Ok(None) }).await }
        };
        let raised = || async {
            let events = client.all_events().await.unwrap();
            events
                .into_iter()
                .filter_map(|e| match e.body {
                    Body::Known(Known::AskRaised(a)) => Some((e.id, a)),
                    _ => None,
                })
                .collect::<Vec<_>>()
        };
        let answer = |id: String, words: &'static str| {
            let http = reqwest::Client::new();
            let url = format!("{base}/board/answer");
            async move {
                let body = serde_json::json!({ "ask": id, "answer": words });
                let res = http.post(url).bearer_auth("tok").json(&body).send().await;
                assert!(res.unwrap().status().is_success());
            }
        };

        ask("Which API user account do I create, and who owns it?", &[])
            .await
            .unwrap();
        let first = raised().await[0].0.clone();
        answer(first.clone(), "The shared one; the marketing lead owns it").await;

        let refused = ask("The invite form is filled in: may I send it?", &[])
            .await
            .unwrap_err()
            .to_string();
        assert!(refused.contains("within the last hour"), "{refused}");
        assert!(refused.contains("The shared one"), "{refused}");
        assert!(refused.contains("--new-fact"), "{refused}");
        assert_eq!(raised().await.len(), 1);

        // A named new fact gets past, and the card shows it.
        ask(
            "The invite form is filled in: may I send it?",
            &["--new-fact", "the tab holds another account"],
        )
        .await
        .unwrap();
        let second = raised().await[1].clone();
        assert_eq!(
            second.1.context.as_deref(),
            Some("New fact: the tab holds another account")
        );
        answer(
            second.0,
            "already decided. WHY DOES THE FLEET NOT TRACK DECISIONS",
        )
        .await;

        ask(
            "'already decided' does not say what was decided: what?",
            &[],
        )
        .await
        .unwrap();
        let third = raised().await[2].1.clone();
        assert_eq!(third.addressee.as_deref(), Some(ROOT), "{third:?}");
        let tells: Vec<_> = client
            .all_events()
            .await
            .unwrap()
            .into_iter()
            .filter_map(|e| match e.body {
                Body::Known(Known::MsgSent(m)) => Some(m),
                _ => None,
            })
            .collect();
        assert!(
            tells
                .iter()
                .any(|m| m.to == ROOT && m.text.contains("find the decision")),
            "{tells:?}"
        );

        // A lead's standing task takes questions that have nothing to do with each other: a
        // second one passes while the first is open, and after it is answered.
        let standing = |question: &'static str| {
            let mut args = vec!["agent-fleet", "--hub", &base, "--token-file"];
            args.push(token.to_str().unwrap());
            args.extend(["--as", ME, "--project", "r", "ask", "task:r/lead", question]);
            args.extend(["--rule", "money", "--why", "It costs."]);
            let ctx = Ctx {
                cli: Cli::try_parse_from(args).unwrap(),
                paths: Paths { dir: data.clone() },
            };
            async move { ask_with(&ctx, Utc::now(), |_, _, _| async { Ok(None) }).await }
        };
        standing("Renew the domain for another year?")
            .await
            .unwrap();
        standing("Buy a second build machine?").await.unwrap();
        let open = standing("Buy a second build machine?").await.unwrap_err();
        assert!(open.to_string().contains("still open"), "{open}");
        let renew = raised().await[3].0.clone();
        answer(renew, "yes").await;
        standing("Which payment card do we use?").await.unwrap();
        let again = standing("Renew that domain for two years?")
            .await
            .unwrap_err();
        assert!(again.to_string().contains("answered card"), "{again}");

        let found = client
            .decisions(&Sought {
                words: "API user account",
                all: true,
                ..Sought::default()
            })
            .await
            .unwrap();
        assert_eq!(found.len(), 1, "{found:?}");
        assert_eq!(found[0].ask.as_deref(), Some(first.as_str()));
        assert_eq!(found[0].whose, "operator");
        server.abort();
    }

    /// #2898: `ask --merge-yes` from the flags to the merge's yes; the hub's refusal reaches the
    /// asker and leaves nothing in the spool; a new head is a new question, the same one a repeat.
    #[tokio::test]
    async fn a_marked_merge_card_is_raised_at_once_or_not_at_all() {
        use crate::event::{AgentRole, Level};

        const ME: &str = "agent:h/s/lead";
        const Q: &str = "Merge o/r#7 and o/r#8: the new export?";
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().join("data");
        std::fs::create_dir_all(&data).unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let mut h = hub::Hub::new(Store::open(&data.join("hub.db")).unwrap()).unwrap();
        h.read_book();
        let app = hub::router(h, "tok".into());
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let token = dir.path().join("token");
        std::fs::write(&token, "tok").unwrap();
        let spool = data.join("spool.jsonl");
        let client = Client::new(&base, "tok".into(), spool.clone());
        let host = Actor {
            kind: ActorKind::Host,
            id: "host:h".into(),
        };
        let role = Known::AgentRole(AgentRole {
            agent: ME.into(),
            level: Some(Level::DomainLead),
            lead: None,
            domain: None,
        });
        let role = Envelope::new(host, "r", role);
        client.write_unspooled(&role).await.unwrap();

        let (one, two, new) = ("a".repeat(40), "b".repeat(40), "c".repeat(40));
        let ctx_on = |task: &str, question: &str, yes: &str, heads: &[String]| {
            let mut args = vec!["agent-fleet", "--hub", &base, "--token-file"];
            args.push(token.to_str().unwrap());
            args.extend(["--as", ME, "--project", "r", "ask", task, question]);
            args.extend(["--rule", "merge approval", "--why", "Yours."]);
            args.extend(["--option", "Merge it", "--option", "No", "--merge-yes", yes]);
            args.extend(heads.iter().flat_map(|h| ["--head", h.as_str()]));
            Ctx {
                cli: Cli::try_parse_from(args).unwrap(),
                paths: Paths { dir: data.clone() },
            }
        };
        let ctx =
            |question: &str, yes: &str, heads: &[String]| ctx_on("task:r/1", question, yes, heads);
        let ask = |question: &str, yes: &str, heads: &[String], now: DateTime<Utc>| {
            let ctx = ctx(question, yes, heads);
            async move { ask_with(&ctx, now, |_, _, _| async { Ok(None) }).await }
        };
        let raised = || async {
            let events = client.all_events().await.unwrap();
            let cards = events.into_iter().filter_map(|e| match e.body {
                Body::Known(Known::AskRaised(a)) => Some((e.id, a)),
                _ => None,
            });
            cards.collect::<Vec<_>>()
        };
        let answer = |id: String, words: &'static str| {
            let http = reqwest::Client::new();
            let url = format!("{base}/board/answer");
            async move {
                let body = serde_json::json!({ "ask": id, "answer": words, "approve": false });
                let res = http.post(url).bearer_auth("tok").json(&body).send().await;
                assert!(res.unwrap().status().is_success());
            }
        };
        let unspooled = || {
            std::fs::read_to_string(&spool)
                .unwrap_or_default()
                .is_empty()
        };
        let now = Utc::now();
        let old = [format!("o/r#7@{one}"), format!("o/r#8@{two}")];

        for (question, yes, heads, why) in [
            (
                Q,
                "Merge",
                old.to_vec(),
                "not exactly one of the card's options",
            ),
            (Q, "Merge it", vec!["o/r#7@abc".into()], "not 40 hex digits"),
            ("Merge it?", "Merge it", old.to_vec(), "names o/r#7"),
        ] {
            let said = ask(question, yes, &heads, now).await.unwrap_err();
            assert!(format!("{said:#}").contains(why), "{why}: {said:#}");
            assert!(raised().await.is_empty() && unspooled(), "{why}");
        }

        ask(Q, "Merge it", &old, now).await.unwrap();
        let (first, card) = raised().await[0].clone();
        assert_eq!(card.reference.as_deref(), Some("o/r#7"));
        let mark = card.merge_yes.unwrap();
        assert_eq!(mark.option, "Merge it");
        let merges: Vec<_> = mark.merges.iter().map(|m| (m.pr, &m.head)).collect();
        assert_eq!(merges, [(7, &one), (8, &two)]);
        // The same merges, in another order, while the card is open, just answered, and later.
        let turned = [old[1].clone(), old[0].clone()];
        let open = ask(Q, "Merge it", &turned, now).await.unwrap_err();
        assert!(open.to_string().contains("still open"), "{open}");
        answer(first.clone(), "No").await;
        let again = ask(Q, "Merge it", &turned, now).await.unwrap_err();
        assert!(
            again.to_string().contains("within the last hour"),
            "{again}"
        );
        let later = now + chrono::Duration::hours(3);
        let again = ask(Q, "Merge it", &old, later).await.unwrap_err();
        assert!(again.to_string().contains("answered before"), "{again}");

        // One head moved: the no at the old one is shown and stops nothing, at either time.
        let moved = [format!("o/r#7@{new}"), old[1].clone()];
        for at in [now, later] {
            let c = ctx(Q, "Merge it", &moved);
            let s = c.state().await.unwrap();
            let mark = MergeYes {
                option: "Merge it".into(),
                merges: vec![MergeAsked {
                    repo: "o/r".into(),
                    pr: 7,
                    head: new.clone(),
                }],
            };
            let shown = look_back(&c, at, &s, "task:r/1", Q, Some(&mark), true).await;
            let shown = shown.unwrap();
            assert!(shown.contains(&first) && shown.contains("No"), "{shown}");
        }
        ask(Q, "Merge it", &moved, later).await.unwrap();
        let second = raised().await[1].0.clone();
        // "Already decided" sends no marked card to the lead: only the operator can press it.
        answer(second.clone(), "already decided").await;
        let next = [format!("o/r#7@{new}"), format!("o/r#8@{new}")];
        ask(Q, "Merge it", &next, now).await.unwrap();
        let (third, card) = raised().await[2].clone();
        assert_eq!(card.addressee, None);
        // The page's own post, `approve: false`, is the yes.
        answer(third.clone(), "Merge it").await;
        let s = client.state().await.unwrap();
        assert!(s.asks[&third].merge_yes_at().is_some());
        assert!(s.asks[&second].merge_yes_at().is_none());

        // Other words, another task and a day later: the open card asks for the same merges.
        let next = [format!("o/r#7@{new}"), format!("o/r#8@{one}")];
        ask(Q, "Merge it", &next, now).await.unwrap();
        let open = raised().await[3].0.clone();
        let (other, day) = ("Take o/r#8 and o/r#7 in?", now + chrono::Duration::days(1));
        let twice = ask(other, "Merge it", &next, day).await.unwrap_err();
        let twice = twice.to_string();
        assert!(
            twice.contains("still open") && twice.contains(&format!("({open})")),
            "{twice}"
        );
        // Asked on another task, the refusal says where the open card is.
        let elsewhere = ctx_on("task:r/2", other, "Merge it", &next);
        let there = ask_with(&elsewhere, day, |_, _, _| async { Ok(None) }).await;
        let there = there.unwrap_err().to_string();
        assert!(there.contains(&format!("({open}, on task:r/1)")), "{there}");

        // An unmarked card is raised; its warning, followed word for word, raises the marked one.
        let run = |me: &str, args: &[&str]| {
            let mut all = vec!["agent-fleet", "--hub", &base, "--token-file"];
            all.push(token.to_str().unwrap());
            all.extend(["--as", me, "--project", "r"]);
            all.extend(args);
            let ctx = Ctx {
                cli: Cli::try_parse_from(all).unwrap(),
                paths: Paths { dir: data.clone() },
            };
            async move { ask_with(&ctx, now, |_, _, _| async { Ok(None) }).await }
        };
        let words = format!("Merge o/r#9 at {one}?");
        let mut bare = vec!["ask", "task:r/9", &words, "--ref", "o/r#9"];
        bare.extend(["--rule", "merge approval", "--why", "Yours."]);
        bare.extend(["--option", "Merge it", "--option", "No"]);
        run(ME, &bare).await.unwrap();
        let (id, card) = raised().await[4].clone();
        assert!(card.merge_yes.is_none());
        let s = client.state().await.unwrap();
        let said = mark_it(&id, &unmarked(&s, Some("o/r#9"), &words));
        let said = said.replace("<the option that is the yes>", "Merge it");
        let (first, then) = said.split_once(". Then ask again with: ").unwrap();
        let args = |line: &str| -> Vec<String> {
            let parts = line.split('"').enumerate();
            let of = |(i, part): (usize, &str)| match i % 2 {
                1 => vec![part.to_string()],
                _ => part.split_whitespace().map(String::from).collect(),
            };
            parts.flat_map(of).collect()
        };
        let withdraw = args(first.split_once("agent-fleet ").unwrap().1);
        let flags = args(then);
        let mut marked = bare.clone();
        marked.extend(flags.iter().map(String::as_str));
        let early = run(ME, &marked).await.unwrap_err();
        assert!(early.to_string().contains("still open"), "{early}");
        run(ME, &withdraw.iter().map(String::as_str).collect::<Vec<_>>())
            .await
            .unwrap();
        run(ME, &marked).await.unwrap();
        let mark = raised().await[5].1.merge_yes.clone().unwrap();
        assert_eq!((mark.merges[0].pr, &mark.merges[0].head), (9, &one));

        // An implementer's question goes to its lead: the flags are refused before anything is sent.
        const WORKER: &str = "agent:h/s/worker";
        let role = Known::AgentRole(AgentRole {
            agent: WORKER.into(),
            level: Some(Level::Implementer),
            lead: Some(ME.into()),
            domain: None,
        });
        let host = Actor {
            kind: ActorKind::Host,
            id: "host:h".into(),
        };
        let role = Envelope::new(host, "r", role);
        client.write_unspooled(&role).await.unwrap();
        let said = run(WORKER, &marked).await.unwrap_err().to_string();
        assert!(said.contains(&format!("goes to your lead {ME}")), "{said}");
        assert!(said.contains("leave --merge-yes and --head out"), "{said}");
        assert_eq!(raised().await.len(), 6);

        // With no hub it fails, and nothing waits to be sent.
        server.abort();
        let _ = server.await;
        let gone = [format!("o/r#7@{}", "d".repeat(40))];
        assert!(ask(Q, "Merge it", &gone, now).await.is_err());
        assert!(unspooled());
    }

    /// #2898: the warning of a merge card without a mark gives the flags that mark it.
    #[test]
    fn a_merge_card_without_a_mark_is_told_the_flags() {
        let (s, head) = (State::default(), "a".repeat(40));
        let said = |question: &str| mark_it("01A", &unmarked(&s, Some("o/r#7"), question));
        let (named, unnamed) = (
            said(&format!("Merge o/r#7 at {head}?")),
            said("Merge o/r#7?"),
        );
        let said = named;
        assert!(
            said.contains(&format!(
                "--merge-yes \"<the option that is the yes>\" --head o/r#7@{head}"
            )),
            "{said}"
        );
        let said = unnamed;
        assert!(said.contains("names no full head"), "{said}");
        assert!(
            said.contains("--head <owner/repo>#<n>@<full sha>"),
            "{said}"
        );
        assert!(!said.contains('\n'), "{said}");
    }

    /// #1498: a long line and two links on one line are refused; a list, and a long address
    /// inside a short line, are not.
    #[test]
    fn ask_context_refuses_a_wall_of_text_and_takes_a_list() {
        assert_eq!(wall_of_text(hub::ASK_CONTEXT_EXAMPLE), None);
        let long_url = format!("https://example.com/{}", "a".repeat(400));
        for fine in [
            "я".repeat(280),
            format!("- {long_url} the preview"),
            format!("{} {long_url}", "x".repeat(279)),
            format!("Preview: <{long_url}>\r\nLogs: {long_url}"),
            [&"x".repeat(200)[..]; 5].join("\n"),
        ] {
            assert_eq!(wall_of_text(&fine), None, "{fine}");
        }
        let why = wall_of_text(&format!("short\n{}", "я".repeat(281))).unwrap();
        assert!(why.contains("line 2 is 281 characters"), "{why}");
        assert!(why.ends_with(hub::ASK_CONTEXT_EXAMPLE), "{why}");
        assert!(wall_of_text(&format!("{} {long_url}", "x".repeat(280))).is_some());
        let why = wall_of_text("see https://example.com/1 (https://example.com/2)").unwrap();
        assert!(why.contains("line 1 has 2 links"), "{why}");
    }

    /// #2351: http(s) links are taken from the question, context and options; local paths,
    /// `claude.ai`, code spans and command lines are left out.
    #[test]
    fn ask_links_to_check_extracts_http_urls_and_skips_local_claude_code_and_commands() {
        let context = concat!(
            "- (https://example.com/ctx) and `https://example.com/in-code`\n",
            "- [doc](https://example.com/wiki_(v1)).\n",
            "- https://claude.ai/chat/123\n",
            "- https://app.claude.ai/project\n",
            "- https://notclaude.ai/keep\n",
            "- file:///tmp/report.html and /tmp/local.png\n",
            "$ laptop: curl https://example.com/in-command"
        );
        let options = vec![
            "Open <https://example.com/opt>;".into(),
            "Repeat https://example.com/ctx".into(),
        ];
        assert_eq!(
            links_to_check(
                "Проверь https://example.com/q, please?",
                Some(context),
                &options
            ),
            vec![
                "https://example.com/q",
                "https://example.com/ctx",
                "https://example.com/wiki_(v1)",
                "https://notclaude.ai/keep",
                "https://example.com/opt",
            ]
        );
    }

    /// #2351: private-repo GitHub links and auth-walled / rate-limited HTTP answers do not
    /// refuse the card; a GitHub link confirmed missing by `gh` still refuses.
    #[tokio::test]
    async fn ask_github_and_auth_status_classification_handles_private_repos_and_sign_in() {
        use crate::forge::LinkCheck;
        use reqwest::StatusCode;

        let gh_url = "https://github.com/o/private/pull/7";
        assert_eq!(
            classify_http_status(gh_url, StatusCode::NOT_FOUND, |_| async {
                LinkCheck::Exists
            })
            .await,
            LinkOutcome::Ok
        );
        assert_eq!(
            classify_http_status(gh_url, StatusCode::NOT_FOUND, |_| async {
                LinkCheck::Missing("HTTP 404 Not Found".into())
            })
            .await,
            LinkOutcome::Dead("HTTP 404 Not Found".into())
        );
        assert_eq!(
            classify_http_status(gh_url, StatusCode::NOT_FOUND, |_| async {
                LinkCheck::Unknown
            })
            .await,
            LinkOutcome::NeedsSignIn
        );
        async fn no_gh(_: String) -> crate::forge::LinkCheck {
            panic!("gh must not run for non-GitHub URLs")
        }
        assert_eq!(
            classify_http_status("https://app.example/dash", StatusCode::UNAUTHORIZED, no_gh).await,
            LinkOutcome::NeedsSignIn
        );
        assert_eq!(
            classify_http_status("https://app.example/dash", StatusCode::FORBIDDEN, no_gh).await,
            LinkOutcome::NeedsSignIn
        );
        assert_eq!(
            classify_http_status(
                "https://app.example/dash",
                StatusCode::TOO_MANY_REQUESTS,
                no_gh
            )
            .await,
            LinkOutcome::RateLimited
        );
        assert_eq!(
            classify_http_status("https://app.example/missing", StatusCode::NOT_FOUND, no_gh).await,
            LinkOutcome::Dead("HTTP 404 Not Found".into())
        );
    }

    /// #2351: `ask` checks http(s) links against a local server (HEAD with GET fallback); a good
    /// card raises, 401/403 raises with a sign-in note, and a 404/500/unreachable target refuses
    /// with the link and reason.
    #[tokio::test]
    async fn ask_checks_links_against_local_server_and_refuses_dead_ones() {
        use axum::Router;
        use axum::http::StatusCode;
        use axum::response::Redirect;
        use axum::routing::{get, head};

        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().join("data");
        std::fs::create_dir_all(&data).unwrap();
        let hub_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let hub_base = format!("http://{}", hub_listener.local_addr().unwrap());
        let hub_app = hub::router(
            hub::Hub::new(Store::open(&data.join("hub.db")).unwrap()).unwrap(),
            "tok".into(),
        );
        let hub_server =
            tokio::spawn(async move { axum::serve(hub_listener, hub_app).await.unwrap() });
        let token = dir.path().join("token");
        std::fs::write(&token, "tok").unwrap();

        let web_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let web_base = format!("http://{}", web_listener.local_addr().unwrap());
        let web_app = Router::new()
            .route("/ok", get(|| async { "ok" }))
            .route(
                "/get-only",
                head(|| async { StatusCode::METHOD_NOT_ALLOWED }).get(|| async { "ok" }),
            )
            .route("/redirect", get(|| async { Redirect::temporary("/ok") }))
            .route("/auth", get(|| async { StatusCode::UNAUTHORIZED }))
            .route("/forbidden", get(|| async { StatusCode::FORBIDDEN }))
            .route("/missing", get(|| async { StatusCode::NOT_FOUND }))
            .route(
                "/broken",
                get(|| async { StatusCode::INTERNAL_SERVER_ERROR }),
            );
        let web_server =
            tokio::spawn(async move { axum::serve(web_listener, web_app).await.unwrap() });

        let dead_port = {
            let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            l.local_addr().unwrap().port()
        };
        let seed = Client::new(&hub_base, "tok".into(), data.join("spool.jsonl"));
        let make_ctx = |q: &str, extra: &[&str]| {
            let mut args = vec!["agent-fleet", "--hub", &hub_base, "--token-file"];
            args.push(token.to_str().unwrap());
            args.extend([
                "--as",
                "agent:h/s/lead",
                "--project",
                "r",
                "ask",
                "task:r/1",
                q,
                "--rule",
                "product choice",
                "--why",
                "Check links.",
            ]);
            args.extend(extra);
            Ctx {
                cli: Cli::try_parse_from(args).unwrap(),
                paths: Paths { dir: data.clone() },
            }
        };
        let now = Utc::now();

        // Dead 404 in context refuses and writes nothing.
        let dead_404 = format!("{web_base}/missing");
        let err = ask(&make_ctx("Ship?", &["--context", &dead_404]), now)
            .await
            .unwrap_err()
            .to_string();
        assert!(err.contains(&dead_404) && err.contains("404"), "{err}");

        // Dead 500 in option refuses and writes nothing.
        let dead_500 = format!("{web_base}/broken");
        let err = ask(
            &make_ctx("Ship?", &["--option", &format!("Check {dead_500}")]),
            now,
        )
        .await
        .unwrap_err()
        .to_string();
        assert!(err.contains(&dead_500) && err.contains("500"), "{err}");

        // Dead closed port in question refuses and writes nothing.
        let dead_conn = format!("http://127.0.0.1:{dead_port}/nope");
        let err = ask(&make_ctx(&format!("See {dead_conn}?"), &[]), now)
            .await
            .unwrap_err()
            .to_string();
        assert!(err.contains(&dead_conn), "{err}");
        assert!(seed.all_events().await.unwrap().is_empty());

        // Good links (HEAD 200, HEAD 405 -> GET 200, redirect), plus claude.ai and a local path,
        // all pass and raise the card with no unchecked note.
        let ctx_text = format!(
            "- {web_base}/get-only\n- {web_base}/redirect\n- https://claude.ai/chat/1\n- /tmp/local.txt"
        );
        ask(
            &make_ctx(
                &format!("See {web_base}/ok?"),
                &[
                    "--context",
                    &ctx_text,
                    "--option",
                    &format!("Open {web_base}/ok"),
                ],
            ),
            now,
        )
        .await
        .unwrap();

        // 401 and 403 raise the card with the sign-in unchecked note.
        ask(
            &make_ctx("Check auth?", &["--context", &format!("{web_base}/auth")]),
            now,
        )
        .await
        .unwrap();
        ask(
            &make_ctx(
                "Check forbidden?",
                &["--context", &format!("{web_base}/forbidden")],
            ),
            now,
        )
        .await
        .unwrap();

        let events = seed.all_events().await.unwrap();
        assert_eq!(events.len(), 3);
        let ctx_of = |i: usize| match &events[i].body {
            Body::Known(Known::AskRaised(raised)) => raised.context.as_deref().unwrap_or(""),
            _ => panic!("expected ask.raised"),
        };
        assert!(!ctx_of(0).contains("not checked"), "{:?}", ctx_of(0));
        assert!(ctx_of(1).contains(LINKS_SIGN_IN_NOTE), "{:?}", ctx_of(1));
        assert!(ctx_of(2).contains(LINKS_SIGN_IN_NOTE), "{:?}", ctx_of(2));

        web_server.abort();
        hub_server.abort();
    }

    #[tokio::test]
    async fn a_name_is_looked_up_and_the_probe_keeps_its_port() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let app = axum::Router::new().route("/", axum::routing::get(|| async { "ok" }));
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let client = reqwest::Client::builder()
            .dns_resolver(std::sync::Arc::new(super::DetachedDns))
            .build()
            .unwrap();
        let got = client.get(format!("http://localhost:{port}/")).send().await;
        assert!(got.unwrap().status().is_success());
    }

    #[tokio::test]
    async fn a_link_only_the_operator_can_open_raises_the_card_in_backticks() {
        // Nothing listens on port 1.
        let link = "http://127.0.0.1:1/page";
        let refused = super::check_links(&format!("See {link}"), None, &[]).await;
        let why = refused.unwrap_err().to_string();
        assert!(why.ends_with(super::LINKS_ONLY_OPERATOR), "{why}");
        let quoted = format!("See `{link}`, on your own computer");
        assert_eq!(super::check_links(&quoted, None, &[]).await.unwrap(), None);
    }

    /// #2351: when the asking host is offline (no route, macOS offline DNS failure, or every
    /// remote link timing out), the card is still raised with a note; an online bad domain, a
    /// timeout beside an answered remote link, or a dead link still refuses.
    #[tokio::test]
    async fn ask_with_no_network_raises_card_with_unchecked_note() {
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
        let seed = Client::new(&base, "tok".into(), data.join("spool.jsonl"));
        let make_ctx = |q: &str, extra: &[&str]| {
            let mut args = vec!["agent-fleet", "--hub", &base, "--token-file"];
            args.push(token.to_str().unwrap());
            args.extend([
                "--as",
                "agent:h/s/lead",
                "--project",
                "r",
                "ask",
                "task:r/1",
                q,
                "--rule",
                "product choice",
                "--why",
                "Check offline.",
            ]);
            args.extend(extra);
            Ctx {
                cli: Cli::try_parse_from(args).unwrap(),
                paths: Paths { dir: data.clone() },
            }
        };
        let offline = |q: String, c: Option<String>, o: Vec<String>| async move {
            check_links_with(
                links_to_check(&q, c.as_deref(), &o),
                |_| async { LinkOutcome::NoNetwork },
                || Some(false),
            )
            .await
        };
        let now = Utc::now();

        // Card with existing context gets the unchecked note appended.
        ask_with(
            &make_ctx("Ship?", &["--context", "- https://example.com/a preview"]),
            now,
            offline,
        )
        .await
        .unwrap();
        // Card with no context gets the unchecked note as its context.
        ask_with(&make_ctx("See https://example.com/b?", &[]), now, offline)
            .await
            .unwrap();

        let events = seed.all_events().await.unwrap();
        assert_eq!(events.len(), 2);
        let contexts: Vec<_> = events
            .iter()
            .map(|e| match &e.body {
                Body::Known(Known::AskRaised(a)) => a.context.as_deref().unwrap_or(""),
                _ => panic!("expected ask.raised"),
            })
            .collect();
        assert!(
            contexts[0].contains("- https://example.com/a preview")
                && contexts[0].contains(LINKS_UNCHECKED_NOTE),
            "{:?}",
            contexts[0]
        );
        assert_eq!(contexts[1], LINKS_UNCHECKED_NOTE);

        // macOS offline DNS text ("nodename nor servname provided, or not known"): passes with
        // note when the host has no route, and refuses when the host is online.
        let mac_dns =
            "failed to lookup address information: nodename nor servname provided, or not known";
        assert_eq!(
            check_links_with(
                vec!["https://example.com/a".into()],
                |_| async { LinkOutcome::DnsFailed(mac_dns.into()) },
                || Some(false),
            )
            .await
            .unwrap()
            .as_deref(),
            Some(LINKS_UNCHECKED_NOTE)
        );
        let err = check_links_with(
            vec!["https://no-such-domain.invalid/a".into()],
            |_| async { LinkOutcome::DnsFailed(mac_dns.into()) },
            || Some(true),
        )
        .await
        .unwrap_err()
        .to_string();
        assert!(
            err.contains("https://no-such-domain.invalid/a") && err.contains("nodename"),
            "{err}"
        );

        // When every remote link times out (no answer at all), the card still goes with a note.
        assert_eq!(
            check_links_with(
                vec!["https://a.example/1".into(), "https://b.example/2".into()],
                |_| async { LinkOutcome::TimedOut },
                || Some(true),
            )
            .await
            .unwrap()
            .as_deref(),
            Some(LINKS_TIMED_OUT_NOTE)
        );

        // When another remote link answered, a timed-out link is refused.
        let err = check_links_with(
            vec![
                "https://good.example/1".into(),
                "https://hung.example/2".into(),
            ],
            |url| async move {
                if url.contains("good") {
                    LinkOutcome::Ok
                } else {
                    LinkOutcome::TimedOut
                }
            },
            || Some(true),
        )
        .await
        .unwrap_err()
        .to_string();
        assert!(
            err.contains("https://hung.example/2") && err.contains("timed out"),
            "{err}"
        );

        // A dead link alongside a no-network link still refuses.
        let err = check_links_with(
            vec![
                "https://example.com/a".into(),
                "http://127.0.0.1:9/dead".into(),
            ],
            |url| async move {
                if url.contains("127.0.0.1") {
                    LinkOutcome::Dead("connection refused".into())
                } else {
                    LinkOutcome::NoNetwork
                }
            },
            || Some(false),
        )
        .await
        .unwrap_err()
        .to_string();
        assert!(err.contains("http://127.0.0.1:9/dead"), "{err}");

        server.abort();
    }

    /// #1641: `--run` writes a line per command under the facts, and what would not be copied
    /// as it reads is refused, however the line was written.
    #[test]
    fn ask_run_writes_command_lines_and_refuses_what_a_reader_cannot_see() {
        let run = |context: Option<&str>, run: &[&str]| {
            let run: Vec<String> = run.iter().map(|c| c.to_string()).collect();
            with_commands(context, "laptop", &run)
        };
        assert_eq!(run(Some("Facts."), &[]).unwrap().unwrap(), "Facts.");
        assert_eq!(run(None, &[]).unwrap(), None);
        let long = format!("echo {}", "x".repeat(400));
        let all = run(Some("Facts.\n"), &["kill 1 2", "$ ls -a ", &long])
            .unwrap()
            .unwrap();
        assert_eq!(
            all,
            format!("Facts.\n\n$ laptop: kill 1 2\n$ laptop: ls -a\n$ laptop: {long}")
        );
        assert_eq!(wall_of_text(&all), None);
        assert_eq!(
            run(None, &["curl https://a.example https://b.example"])
                .unwrap()
                .as_deref()
                .and_then(wall_of_text),
            None
        );
        for c in [
            '\n',
            '\t',
            '\u{1b}',
            '\u{a0}',
            '\u{200b}',
            '\u{202e}',
            '\u{2028}',
            '\u{2066}',
            '\u{feff}',
            '\u{e0041}',
        ] {
            let why = run(None, &[&format!("rm{c}x")]).unwrap_err().to_string();
            assert!(why.contains(&format!("U+{:04X}", u32::from(c))), "{why}");
        }
        assert!(run(Some("$ rm \u{202e}x"), &[]).is_err());
        assert!(run(None, &["  "]).is_err());
        assert!(run(None, &[&"x".repeat(1001)]).is_err());
        assert!(run(None, &[&"я".repeat(1000)]).is_ok());
        assert!(with_commands(None, "my laptop", &[]).is_err());
    }

    /// `ask show` of an id the state does not hold: one line and a failure (exit code 1).
    #[tokio::test]
    async fn ask_show_of_an_unknown_id_fails_in_one_line() {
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
        let mut args = vec!["agent-fleet", "--hub", &base, "--token-file"];
        args.push(token.to_str().unwrap());
        args.extend(["ask", "show", "01NO\u{1b}SUCH"]);
        let ctx = Ctx {
            cli: Cli::try_parse_from(args).unwrap(),
            paths: Paths {
                dir: dir.path().to_path_buf(),
            },
        };
        let e = ask(&ctx, Utc::now()).await.unwrap_err().to_string();
        assert!(e.starts_with("no question 01NO⟨U+001B⟩SUCH:"), "{e}");
        assert!(!e.contains('\n'), "{e}");
        server.abort();
    }

    /// #1498: agents are shown the example the refusal shows.
    #[test]
    fn the_help_and_the_shipped_texts_show_the_context_example() {
        let help = crate::cli::Cli::command()
            .find_subcommand_mut("ask")
            .unwrap()
            .render_long_help()
            .to_string();
        for text in [
            help.as_str(),
            include_str!("../../docs/brief.example.md"),
            include_str!("../../agents/coordinator.md"),
        ] {
            for line in hub::ASK_CONTEXT_EXAMPLE.lines() {
                assert!(text.contains(line), "{line} is not in: {text}");
            }
        }
    }

    /// #1252: `ask` writes the caller's lead and its task's issue; the root, whose task names
    /// no lead, is named itself: an ask is never refused for a missing lead.
    #[tokio::test]
    async fn ask_writes_the_lead_and_the_reference_and_falls_back_to_the_caller() {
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
        let (root, lead, worker) = ("agent:h/s/root", "agent:h/s/lead", "agent:h/s/w");
        let seed = Client::new(&base, "tok".into(), data.join("spool.jsonl"));
        let by = |id: &str, body: Known| {
            let actor = Actor {
                kind: ActorKind::Agent,
                id: id.into(),
            };
            Envelope::new(actor, "r", body).task("task:r/7")
        };
        let role = |agent: &str, level, lead: Option<&str>| {
            Known::AgentRole(AgentRole {
                agent: agent.into(),
                level: Some(level),
                lead: lead.map(str::to_string),
                domain: None,
            })
        };
        for e in [
            by(root, role(root, Level::RootCoordinator, None)),
            by(root, role(worker, Level::Implementer, Some(lead))),
            by(
                root,
                Known::TaskCreated(TaskCreated {
                    title: "t".into(),
                    url: Some("https://github.com/o/r/issues/7".into()),
                }),
            ),
        ] {
            seed.write_exclusive(&e).await.unwrap();
        }
        let run = |me: &str, extra: &[&str]| {
            let mut args = vec!["agent-fleet", "--hub", &base, "--token-file"];
            args.push(token.to_str().unwrap());
            args.extend(["--as", me, "--project", "r", "ask", "task:r/7", "q"]);
            args.extend(["--rule", "money", "--why", "It costs money."]);
            args.extend(extra);
            Ctx {
                cli: Cli::try_parse_from(args).unwrap(),
                paths: Paths { dir: data.clone() },
            }
        };
        let now = Utc::now();
        ask(&run(worker, &[]), now).await.unwrap();
        ask(&run(root, &[]), now).await.unwrap();
        // The same question while its card is open names what changed (#2509).
        let mut again = vec!["--lead", "agent:h/s/x", "--ref", "o/r#9"];
        again.extend(["--new-fact", "another PR"]);
        let named = run(root, &again);
        ask(&named, now).await.unwrap();
        // #1750: with its lead up, the implementer's ask and its ASK tell are for that lead,
        // which is told; the others' are for the operator.
        for e in [
            by(root, role(lead, Level::DomainLead, None)),
            Envelope::new(
                Actor {
                    kind: ActorKind::Host,
                    id: "host:h".into(),
                },
                "r",
                Known::AgentUp(AgentUp {
                    agent: lead.into(),
                    host: "h".into(),
                    kind: None,
                    state: AgentState::Idle,
                    pane: None,
                }),
            ),
            by(
                root,
                Known::TaskAssigned(TaskAssigned {
                    agent: worker.into(),
                    lead: Some(lead.into()),
                    expect: None,
                }),
            ),
        ] {
            seed.write_exclusive(&e).await.unwrap();
        }
        ask(&run(worker, &[]), now).await.unwrap();
        let mut args = vec!["agent-fleet", "--hub", &base, "--token-file"];
        args.push(token.to_str().unwrap());
        args.extend([
            "--as",
            worker,
            "--project",
            "r",
            "tell",
            lead,
            "ASK",
            "task:r/7",
            "which?",
        ]);
        let told = Ctx {
            cli: Cli::try_parse_from(args).unwrap(),
            paths: Paths { dir: data.clone() },
        };
        crate::cli::tells::tell(&told).await.unwrap();
        let events = seed.all_events().await.unwrap();
        let addressed: Vec<_> = events
            .iter()
            .filter_map(|e| match &e.body {
                Body::Known(Known::AskRaised(d)) => Some(d.addressee.as_deref()),
                _ => None,
            })
            .collect();
        assert_eq!(addressed, [Some(lead), None, None, Some(lead), Some(lead)]);
        let rung: Vec<_> = events
            .iter()
            .filter_map(|e| match &e.body {
                Body::Known(Known::MsgSent(m)) => Some(m),
                _ => None,
            })
            .filter(|m| m.to == lead && m.kind == "ASK")
            .collect();
        assert_eq!(rung.len(), 2);
        assert!(
            rung.iter()
                .all(|m| m.text.contains("agent-fleet ask answer"))
        );
        let raised: Vec<_> = events
            .iter()
            .filter_map(|e| match &e.body {
                Body::Known(Known::AskRaised(d)) => {
                    Some((d.lead.as_deref(), d.reference.as_deref()))
                }
                _ => None,
            })
            .collect();
        assert_eq!(
            raised,
            [
                (Some(lead), Some("o/r#7")),
                (Some(root), Some("o/r#7")),
                (Some("agent:h/s/x"), Some("o/r#9")),
                (Some(lead), Some("o/r#7")),
                (Some(lead), Some("o/r#7"))
            ]
        );
        server.abort();
    }

    /// #608: a dep on a task a spooled event creates is not refused offline.
    #[tokio::test]
    async fn spool_creates_a_task_a_spooled_event_creates_or_renames_to() {
        let dir = tempfile::tempdir().unwrap();
        let spool = dir.path().join("spool.jsonl");
        let c = Client::new("http://127.0.0.1:9", "t".into(), spool.clone());
        let me = Actor {
            kind: ActorKind::Agent,
            id: "agent:h/s/a".into(),
        };
        assert!(!spool_creates(&spool, "task:p/new"));
        let created = Envelope::new(
            me.clone(),
            "p",
            Known::TaskCreated(TaskCreated {
                title: "t".into(),
                url: None,
            }),
        );
        assert!(matches!(
            c.write(&created.task("task:p/new")).await.unwrap(),
            Sent::Spooled(_)
        ));
        let renamed = Envelope::new(
            me,
            "p",
            Known::TaskRenamed(event::TaskRenamed {
                to: Some("task:p/newer".into()),
                title: None,
            }),
        );
        c.write(&renamed.task("task:p/new")).await.unwrap();
        assert!(spool_creates(&spool, "task:p/new"));
        assert!(spool_creates(&spool, "task:p/newer"));
        assert!(!spool_creates(&spool, "task:p/other"));
    }

    #[test]
    fn task_add_reclaims_a_finished_task_by_naming_its_terminal_state() {
        let a = "agent:h/s/a";
        let me = Actor {
            kind: ActorKind::Agent,
            id: a.into(),
        };
        let first = claim_of(&State::default(), me.clone(), "p", "task:p/1", a, None);
        assert!(first.re.is_none(), "a first claim names nothing");
        let first = first.into_event();
        let done = Envelope::new(
            me.clone(),
            "p",
            Known::TaskState(TaskStateChanged {
                state: TaskState::Completed,
                reason: None,
            }),
        )
        .task("task:p/1")
        .re(&first.id)
        .into_event();
        let done_id = done.id.clone();
        let known = State::fold(&[first, done]);
        let again = claim_of(&known, me, "p", "task:p/1", a, None);
        assert_eq!(again.re.as_deref(), Some(done_id.as_str()));
        assert_eq!(known.refuses_task_event(&again.into_event()), None);
    }

    #[tokio::test]
    async fn task_rm_orphaned_cancels_dead_and_ownerless_tasks_and_resolves_blockers() {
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
        let actor = |id: &str, kind: ActorKind| Actor {
            kind,
            id: id.into(),
        };
        let assign = |task: &str, owner: &str| {
            Envelope::new(
                actor(owner, ActorKind::Agent),
                "p",
                Known::TaskAssigned(TaskAssigned {
                    expect: None,
                    agent: owner.into(),
                    lead: None,
                }),
            )
            .task(task)
        };
        let assigned1 = assign("task:p/1", "agent:h/s/dead");
        seed.write_exclusive(&assigned1).await.unwrap();
        let assigned2 = assign("task:p/2", "agent:h/s/dead");
        let attempt2 = assigned2.id.clone();
        seed.write_exclusive(&assigned2).await.unwrap();
        seed.write_unspooled(
            &Envelope::new(
                actor("agent:h/s/dead", ActorKind::Agent),
                "p",
                Known::TaskUnassigned(TaskUnassigned { reason: None }),
            )
            .task("task:p/2")
            .re(attempt2),
        )
        .await
        .unwrap();
        seed.write(
            &Envelope::new(
                actor("agent:h/s/dead", ActorKind::Agent),
                "p",
                Known::BlockerRaised(BlockerRaised {
                    agent: None,
                    what: "wait".into(),
                    owner: None,
                    unblocks_when: None,
                    wake_at: None,
                    pid: None,
                    started: None,
                }),
            )
            .task("task:p/1"),
        )
        .await
        .unwrap();
        seed.write(&Envelope::new(
            actor("agent:h/s/sweeper", ActorKind::Agent),
            "p",
            Known::AgentRole(AgentRole {
                agent: "agent:h/s/sweeper".into(),
                level: Some(Level::RootCoordinator),
                lead: None,
                domain: None,
            }),
        ))
        .await
        .unwrap();
        seed.write(&Envelope::new(
            actor("host:h", ActorKind::Host),
            "p",
            Known::AgentUp(AgentUp {
                agent: "agent:h/s/live".into(),
                host: "h".into(),
                kind: None,
                state: AgentState::Idle,
                pane: None,
            }),
        ))
        .await
        .unwrap();
        seed.write_exclusive(&assign("task:p/3", "agent:h/s/live"))
            .await
            .unwrap();
        seed.write(
            &Envelope::new(
                actor("agent:h/s/dead", ActorKind::Agent),
                "p",
                Known::TaskCreated(TaskCreated {
                    title: "queued".into(),
                    url: None,
                }),
            )
            .task("task:p/4"),
        )
        .await
        .unwrap();

        let args = vec![
            "agent-fleet".into(),
            "--hub".into(),
            base.clone(),
            "--token-file".into(),
            token.to_string_lossy().into_owned(),
            "--as".into(),
            "agent:h/s/sweeper".into(),
            "--project".into(),
            "p".into(),
            "task".into(),
            "rm".into(),
            "--orphaned".into(),
        ];
        let cli = Cli::try_parse_from(args).unwrap();
        let ctx = Ctx {
            cli,
            paths: Paths { dir: data },
        };
        sweep_orphaned_tasks(&ctx).await.unwrap();
        let s = seed.state().await.unwrap();
        assert_eq!(s.tasks["task:p/1"].state(), TaskState::Canceled);
        assert_eq!(s.tasks["task:p/1"].owner(), None);
        assert_eq!(s.tasks["task:p/2"].state(), TaskState::Canceled);
        assert_eq!(s.tasks["task:p/3"].state(), TaskState::Working);
        assert_eq!(
            s.tasks["task:p/4"].state(),
            TaskState::Submitted,
            "a submitted task that never had an owner is queued work: the sweep leaves it"
        );
        assert!(s.blockers.is_empty());
        server.abort();
    }

    /// `repo rm`: the checkout leaves the machine's config and the repository's open tasks
    /// end canceled — issue-named or not, another project's are untouched (#785).
    #[tokio::test]
    async fn repo_rm_disconnects_and_cancels_the_repos_open_tasks() {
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
        let cfg = dir.path().join("cfg");
        std::fs::create_dir_all(&cfg).unwrap();
        std::fs::write(
            cfg.join("fleet.toml"),
            "[repos]\n\"o/p\" = \"/checkout/p\"\n",
        )
        .unwrap();
        let seed = Client::new(&base, "tok".into(), data.join("spool"));
        let actor = |id: &str, kind: ActorKind| Actor {
            kind,
            id: id.into(),
        };
        let coord = "agent:h/s/coord";
        seed.write(&Envelope::new(
            actor(coord, ActorKind::Agent),
            "p",
            Known::AgentRole(AgentRole {
                agent: coord.into(),
                level: Some(Level::RootCoordinator),
                lead: None,
                domain: None,
            }),
        ))
        .await
        .unwrap();
        let assign = |task: &str, project: &str| {
            Envelope::new(
                actor("agent:h/s/a", ActorKind::Agent),
                project,
                Known::TaskAssigned(TaskAssigned {
                    expect: None,
                    agent: "agent:h/s/a".into(),
                    lead: None,
                }),
            )
            .task(task)
        };
        seed.write_exclusive(&assign("task:p/1", "p"))
            .await
            .unwrap();
        seed.write_exclusive(&assign("task:p/fix", "p"))
            .await
            .unwrap();
        seed.write_exclusive(&assign("task:q/9", "q"))
            .await
            .unwrap();
        let cli = Cli::try_parse_from(vec![
            "agent-fleet".into(),
            "--hub".into(),
            base,
            "--token-file".into(),
            token.to_string_lossy().into_owned(),
            "--as".into(),
            coord.into(),
            "--project".into(),
            "p".into(),
            "repo".into(),
            "rm".into(),
            "o/p".into(),
        ])
        .unwrap();
        let ctx = Ctx {
            cli,
            paths: Paths { dir: data },
        };
        repo_rm(&ctx, &cfg, "o/p").await.unwrap();
        assert!(
            !crate::fleet_config::registered(&cfg)
                .unwrap()
                .contains_key("o/p"),
            "the checkout left the machine's config"
        );
        let s = seed.state().await.unwrap();
        assert_eq!(s.tasks["task:p/1"].state(), TaskState::Canceled);
        assert_eq!(s.tasks["task:p/fix"].state(), TaskState::Canceled);
        assert_eq!(
            s.tasks["task:q/9"].state(),
            TaskState::Working,
            "another repository's task is untouched"
        );
        server.abort();
    }

    /// Another live host still serving the repository keeps its records in sight: `repo rm`
    /// disconnects this machine but ends none of its tasks.
    #[tokio::test]
    async fn repo_rm_leaves_the_tasks_of_a_still_served_repo() {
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
        let cfg = dir.path().join("cfg");
        std::fs::create_dir_all(&cfg).unwrap();
        std::fs::write(
            cfg.join("fleet.toml"),
            "[repos]\n\"o/p\" = \"/checkout/p\"\n",
        )
        .unwrap();
        let seed = Client::new(&base, "tok".into(), data.join("spool"));
        let actor = |id: &str, kind: ActorKind| Actor {
            kind,
            id: id.into(),
        };
        seed.write(&Envelope::new(
            actor("host:h2", ActorKind::Host),
            "p",
            Known::HostHealth(Box::new(HostHealth {
                host: "h2".into(),
                disk_free: 0,
                disk_total: 0,
                agents: 0,
                machine: None,
                disk: None,
                repos: vec!["o/p".into()],
                numbers_apart: None,
                held: None,
                claude_untrusted: None,
                stats: None,
                commit: None,
                behind_since: None,
                renames: None,
                succeeds: None,
                scanned_at: None,
                heavy_running: None,
                heavy: None,
                homebrew: None,
                with_cleanup: None,
                rotate_refused: None,
                programs: None,
            })),
        ))
        .await
        .unwrap();
        seed.write_exclusive(
            &Envelope::new(
                actor("agent:h/s/a", ActorKind::Agent),
                "p",
                Known::TaskAssigned(TaskAssigned {
                    expect: None,
                    agent: "agent:h/s/a".into(),
                    lead: None,
                }),
            )
            .task("task:p/1"),
        )
        .await
        .unwrap();
        let cli = Cli::try_parse_from(vec![
            "agent-fleet".into(),
            "--hub".into(),
            base,
            "--token-file".into(),
            token.to_string_lossy().into_owned(),
            "--as".into(),
            "agent:h/s/coord".into(),
            "--project".into(),
            "p".into(),
            "repo".into(),
            "rm".into(),
            "o/p".into(),
        ])
        .unwrap();
        let ctx = Ctx {
            cli,
            paths: Paths { dir: data },
        };
        repo_rm(&ctx, &cfg, "o/p").await.unwrap();
        assert!(
            !crate::fleet_config::registered(&cfg)
                .unwrap()
                .contains_key("o/p")
        );
        assert_eq!(
            seed.state().await.unwrap().tasks["task:p/1"].state(),
            TaskState::Working,
            "served elsewhere, the record stays in sight"
        );
        server.abort();
    }

    /// `migrate`: the dry run writes nothing; `--apply` ends what the record decided — a
    /// closed issue and a merged pull request complete, a bare task whose owner is gone and
    /// a task of a disconnected repository cancel, the rest stay (#785).
    #[tokio::test]
    async fn migrate_ends_what_the_record_decided_and_lists_what_stays() {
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
        let gh = dir.path().join("gh");
        crate::write_script(
            &gh,
            concat!(
                "#!/bin/sh\nprintf '%s' '{\"data\":{\"repository\":{",
                "\"r0\":{\"issueState\":\"CLOSED\",\"stateReason\":\"COMPLETED\"},",
                "\"r1\":{\"issueState\":\"OPEN\",\"stateReason\":null},",
                "\"r2\":{\"issueState\":\"CLOSED\",\"stateReason\":\"COMPLETED\"},",
                "\"r3\":{\"issueState\":\"CLOSED\",\"stateReason\":\"NOT_PLANNED\"},",
                "\"r4\":{\"issueState\":\"CLOSED\",\"stateReason\":\"COMPLETED\"},",
                "\"r5\":{\"prState\":\"MERGED\"}}}}'\n"
            ),
        );
        let seed = Client::new(&base, "tok".into(), data.join("spool"));
        let actor = |id: &str, kind: ActorKind| Actor {
            kind,
            id: id.into(),
        };
        // `o/q` is connected only by this machine's fleet.toml.
        let cfg = dir.path().join("cfg");
        std::fs::create_dir_all(&cfg).unwrap();
        std::fs::write(cfg.join("fleet.toml"), "[repos]\n\"o/q\" = \"/x\"\n").unwrap();
        let coord = "agent:h/s/coord";
        seed.write(&Envelope::new(
            actor(coord, ActorKind::Agent),
            "p",
            Known::AgentRole(AgentRole {
                agent: coord.into(),
                level: Some(Level::RootCoordinator),
                lead: None,
                domain: None,
            }),
        ))
        .await
        .unwrap();
        // `o/p` is connected only by `h`'s report — an old one, since a quiet host is not a
        // repository gone.
        let mut report = Envelope::new(
            actor("host:h", ActorKind::Host),
            "p",
            Known::HostHealth(Box::new(HostHealth {
                host: "h".into(),
                disk_free: 0,
                disk_total: 0,
                agents: 0,
                machine: None,
                disk: None,
                repos: vec!["o/p".into()],
                numbers_apart: None,
                held: None,
                claude_untrusted: None,
                stats: None,
                commit: None,
                behind_since: None,
                renames: None,
                succeeds: None,
                scanned_at: None,
                heavy_running: None,
                heavy: None,
                homebrew: None,
                with_cleanup: None,
                rotate_refused: None,
                programs: None,
            })),
        );
        report.ts = Utc::now() - chrono::Duration::minutes(30);
        seed.write(&report).await.unwrap();
        for a in ["agent:h/s/live", "agent:h/s/away"] {
            seed.write(&Envelope::new(
                actor("host:h", ActorKind::Host),
                "p",
                Known::AgentUp(AgentUp {
                    agent: a.into(),
                    host: "h".into(),
                    kind: None,
                    state: AgentState::Idle,
                    pane: None,
                }),
            ))
            .await
            .unwrap();
        }
        // `away` is down but never retired: its tasks stay, whatever the record says.
        seed.write(&Envelope::new(
            actor("host:h", ActorKind::Host),
            "p",
            Known::AgentDown(AgentDown {
                agent: "agent:h/s/away".into(),
                reason: Some("gone from herdr".into()),
                session: None,
            }),
        ))
        .await
        .unwrap();
        // `dead` is gone for good.
        let req = Envelope::new(
            actor("agent:h/s/dead", ActorKind::Agent),
            "p",
            Known::RetireRequested(RetireRequested {
                agent: "agent:h/s/dead".into(),
                host: "h".into(),
                decide: None,
                rule: None,
                replace_lead: None,
            }),
        );
        let re = req.id.clone();
        seed.write(&req).await.unwrap();
        seed.write(
            &Envelope::new(
                actor("host:h", ActorKind::Host),
                "p",
                Known::RetireResult(RetireResult {
                    agent: "agent:h/s/dead".into(),
                    ok: true,
                    outcome: Some(RetireOutcome::Retired),
                    text: "done".into(),
                }),
            )
            .re(&re),
        )
        .await
        .unwrap();
        // `back` retired too, then came up again under the same id: its kept retire must
        // not read as gone for the work it holds now.
        let req = Envelope::new(
            actor("agent:h/s/back", ActorKind::Agent),
            "p",
            Known::RetireRequested(RetireRequested {
                agent: "agent:h/s/back".into(),
                host: "h".into(),
                decide: None,
                rule: None,
                replace_lead: None,
            }),
        );
        let re = req.id.clone();
        seed.write(&req).await.unwrap();
        seed.write(
            &Envelope::new(
                actor("host:h", ActorKind::Host),
                "p",
                Known::RetireResult(RetireResult {
                    agent: "agent:h/s/back".into(),
                    ok: true,
                    outcome: Some(RetireOutcome::Retired),
                    text: "done".into(),
                }),
            )
            .re(&re),
        )
        .await
        .unwrap();
        seed.write(&Envelope::new(
            actor("host:h", ActorKind::Host),
            "p",
            Known::AgentUp(AgentUp {
                agent: "agent:h/s/back".into(),
                host: "h".into(),
                kind: None,
                state: AgentState::Idle,
                pane: None,
            }),
        ))
        .await
        .unwrap();
        let assign = |task: &str, project: &str, owner: &str| {
            Envelope::new(
                actor(owner, ActorKind::Agent),
                project,
                Known::TaskAssigned(TaskAssigned {
                    expect: None,
                    agent: owner.into(),
                    lead: None,
                }),
            )
            .task(task)
        };
        seed.write_exclusive(&assign("task:p/1", "p", "agent:h/s/dead"))
            .await
            .unwrap();
        seed.write_exclusive(&assign("task:p/3", "p", "agent:h/s/live"))
            .await
            .unwrap();
        seed.write_exclusive(&assign("task:p/6", "p", "agent:h/s/away"))
            .await
            .unwrap();
        // `vanish` never came up and was never retired: presence remembers nothing of it,
        // and the day an away record keeps is long past — it is gone for good.
        seed.write_exclusive(&assign("task:p/8", "p", "agent:h/s/vanish"))
            .await
            .unwrap();
        seed.write_exclusive(&assign("task:p/vanish", "p", "agent:h/s/vanish"))
            .await
            .unwrap();
        seed.write_exclusive(&assign("task:p/fix", "p", "agent:h/s/dead"))
            .await
            .unwrap();
        seed.write_exclusive(&assign("task:p/live", "p", "agent:h/s/live"))
            .await
            .unwrap();
        seed.write(
            &Envelope::new(
                actor("agent:h/s/dead", ActorKind::Agent),
                "x",
                Known::TaskCreated(TaskCreated {
                    title: "review".into(),
                    url: Some("https://github.com/o/p/pull/7".into()),
                }),
            )
            .task("task:x/1"),
        )
        .await
        .unwrap();
        seed.write_exclusive(&assign("task:x/1", "x", "agent:h/s/dead"))
            .await
            .unwrap();
        seed.write_exclusive(&assign("task:q/2", "q", "agent:h/s/dead"))
            .await
            .unwrap();
        seed.write_exclusive(&assign("task:v/7", "v", "agent:h/s/live"))
            .await
            .unwrap();
        seed.write_exclusive(&assign("task:w/5", "w", "agent:h/s/away"))
            .await
            .unwrap();
        seed.write_exclusive(&assign("task:z/9", "z", "agent:h/s/dead"))
            .await
            .unwrap();
        seed.write_exclusive(&assign("task:y/adhoc", "y", "agent:h/s/live"))
            .await
            .unwrap();
        seed.write_exclusive(&assign("task:p/back", "p", "agent:h/s/back"))
            .await
            .unwrap();
        // Queued intent: `p/9` names a record (it decides the task), `p/queued` names
        // none (the queue drops its own line).
        for (id, url) in [("task:p/9", None), ("task:p/queued", None::<&str>)] {
            seed.write(
                &Envelope::new(
                    actor(coord, ActorKind::Agent),
                    "p",
                    Known::TaskCreated(TaskCreated {
                        title: "queued".into(),
                        url: url.map(str::to_string),
                    }),
                )
                .task(id),
            )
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
            coord.into(),
            "--instance".into(),
            "m785".into(),
            "migrate".into(),
        ])
        .unwrap();
        let ctx = Ctx {
            cli,
            paths: Paths { dir: data },
        };
        migrate_tasks(&ctx, gh.to_str().unwrap(), false, Some(&cfg))
            .await
            .unwrap();
        let s = seed.state().await.unwrap();
        for (id, t) in &s.tasks {
            assert!(!t.state().is_terminal(), "{id}: a dry run ends nothing");
        }
        migrate_tasks(&ctx, gh.to_str().unwrap(), true, Some(&cfg))
            .await
            .unwrap();
        let s = seed.state().await.unwrap();
        assert_eq!(s.tasks["task:p/1"].state(), TaskState::Completed);
        assert_eq!(
            s.tasks["task:x/1"].state(),
            TaskState::Completed,
            "the merged pull request completes its task"
        );
        assert_eq!(
            s.tasks["task:p/8"].state(),
            TaskState::Canceled,
            "an owner presence no longer remembers is gone: its record's close ends the task"
        );
        assert_eq!(
            s.tasks["task:p/vanish"].state(),
            TaskState::Canceled,
            "a vanished owner's bare task ends with it"
        );
        assert_eq!(s.tasks["task:p/fix"].state(), TaskState::Canceled);
        assert_eq!(s.tasks["task:z/9"].state(), TaskState::Canceled);
        assert_eq!(
            s.tasks["task:q/2"].state(),
            TaskState::Completed,
            "a repo in only the machine's fleet.toml is still connected"
        );
        assert_eq!(s.tasks["task:p/3"].state(), TaskState::Working);
        assert_eq!(
            s.tasks["task:v/7"].state(),
            TaskState::Working,
            "a live owner's task stays in a truly gone repository"
        );
        assert_eq!(
            s.tasks["task:p/6"].state(),
            TaskState::Working,
            "a closed record does not end a merely-away owner's task"
        );
        assert_eq!(
            s.tasks["task:w/5"].state(),
            TaskState::Working,
            "a gone repository does not end a merely-away owner's task"
        );
        assert_eq!(s.tasks["task:p/live"].state(), TaskState::Working);
        assert_eq!(
            s.tasks["task:y/adhoc"].state(),
            TaskState::Working,
            "live work stays even where the project names no connected repository"
        );
        assert_eq!(
            s.tasks["task:p/9"].state(),
            TaskState::Completed,
            "queued intent names a record and the record decides it"
        );
        assert_eq!(
            s.tasks["task:p/queued"].state(),
            TaskState::Submitted,
            "queued intent that names no record stays"
        );
        assert_eq!(
            s.tasks["task:p/back"].state(),
            TaskState::Working,
            "an owner retired then up again under the same id holds live work"
        );
        server.abort();
    }

    #[tokio::test]
    async fn migrate_apply_is_the_root_coordinators_call() {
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
        let cli = Cli::try_parse_from(vec![
            "agent-fleet".into(),
            "--hub".into(),
            base,
            "--token-file".into(),
            token.to_string_lossy().into_owned(),
            "--as".into(),
            "agent:h/s/lead".into(),
            "--instance".into(),
            "m785".into(),
            "migrate".into(),
            "--apply".into(),
        ])
        .unwrap();
        let ctx = Ctx {
            cli,
            paths: Paths { dir: data },
        };
        let err = migrate_tasks(&ctx, "true", true, None).await.unwrap_err();
        assert!(
            err.to_string().contains("root coordinator"),
            "migrate --apply is the root coordinator's: {err:#}"
        );
        server.abort();
    }

    #[tokio::test]
    async fn orphan_sweep_reports_a_refused_task_and_continues() {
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
        let actor = |id: &str| Actor {
            kind: ActorKind::Agent,
            id: id.into(),
        };
        let assign = |task: &str, owner: &str| {
            Envelope::new(
                actor(owner),
                "p",
                Known::TaskAssigned(TaskAssigned {
                    expect: None,
                    agent: owner.into(),
                    lead: None,
                }),
            )
            .task(task)
        };
        let release = |task: &str, owner: &str| {
            Envelope::new(
                actor(owner),
                "p",
                Known::TaskUnassigned(TaskUnassigned { reason: None }),
            )
            .task(task)
        };
        let assigned1 = assign("task:p/1", "agent:h/s/dead");
        let attempt1 = assigned1.id.clone();
        seed.write_exclusive(&assigned1).await.unwrap();
        seed.write_unspooled(&release("task:p/1", "agent:h/s/dead").re(attempt1))
            .await
            .unwrap();
        let assigned2 = assign("task:p/2", "agent:h/s/sweeper");
        let attempt2 = assigned2.id.clone();
        seed.write_exclusive(&assigned2).await.unwrap();
        seed.write_unspooled(&release("task:p/2", "agent:h/s/sweeper").re(attempt2))
            .await
            .unwrap();

        let cli = Cli::try_parse_from(vec![
            "agent-fleet".into(),
            "--hub".into(),
            base.clone(),
            "--token-file".into(),
            token.to_string_lossy().into_owned(),
            "--as".into(),
            "agent:h/s/sweeper".into(),
            "--project".into(),
            "p".into(),
            "task".into(),
            "rm".into(),
            "--orphaned".into(),
        ])
        .unwrap();
        let ctx = Ctx {
            cli,
            paths: Paths { dir: data },
        };
        let err = sweep_orphaned_tasks(&ctx).await.unwrap_err();
        assert!(err.to_string().contains("task:p/1"), "{err:#}");
        let s = seed.state().await.unwrap();
        assert_eq!(s.tasks["task:p/1"].state(), TaskState::Working);
        assert_eq!(
            s.tasks["task:p/2"].state(),
            TaskState::Canceled,
            "one refused task must not keep the rest orphaned"
        );
        server.abort();
    }

    /// #3035: before the person's yes, a command refuses before it writes anything, and a
    /// lead's spawn request leaves nothing in the spool.
    #[tokio::test]
    async fn a_goal_that_waits_for_the_persons_yes_is_refused_before_a_write() {
        use crate::event::{Actor, ActorKind, AgentRole, Envelope, Known, Level};
        use crate::store::Store;
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().join("data");
        std::fs::create_dir_all(&data).unwrap();
        let (root, lead, worker) = ("agent:h/s/root", "agent:h/s/lead", "agent:h/s/w");
        let say = |id: &str, body: Known| {
            let kind = match id.split(':').next() {
                Some("human") => ActorKind::Human,
                Some("host") => ActorKind::Host,
                _ => ActorKind::Agent,
            };
            Envelope::new(
                Actor {
                    kind,
                    id: id.into(),
                },
                "r",
                body,
            )
        };
        // Written to the log as a later release's hub would: this one refuses to.
        let store = Store::open(&data.join("hub.db")).unwrap();
        let mut seeded = Vec::new();
        for (agent, level, above) in [
            (root, Level::RootCoordinator, None),
            (lead, Level::DomainLead, Some(root)),
            (worker, Level::Implementer, Some(lead)),
        ] {
            let up = serde_json::from_value(serde_json::json!({
                "type": "agent.up",
                "data": {"agent": agent, "host": "h", "state": "idle", "pane": agent},
            }));
            seeded.push(say("host:h", up.unwrap()));
            seeded.push(say(
                root,
                Known::AgentRole(AgentRole {
                    agent: agent.into(),
                    level: Some(level),
                    lead: above.map(str::to_string),
                    domain: None,
                }),
            ));
        }
        for (actor, kind, data) in [
            (
                crate::event::BOARD_ACTOR,
                "goal.created",
                serde_json::json!({"goal": "goal:a", "project": "r", "text": "A"}),
            ),
            (
                crate::event::BOARD_ACTOR,
                "goal.given",
                serde_json::json!({"goal": "goal:a", "lead": lead}),
            ),
            (
                crate::event::BOARD_ACTOR,
                "goal.workflow",
                serde_json::json!({"goal": "goal:a", "mode": "interview"}),
            ),
        ] {
            let body = serde_json::json!({"type": kind, "data": data});
            seeded.push(say(actor, serde_json::from_value(body).unwrap()));
        }
        for e in seeded {
            store.append(&e.into_event()).unwrap();
        }
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let mut hub = hub::Hub::new(store).unwrap();
        hub.switch_stages_on();
        let app = hub::router(hub, "tok".into());
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let token = dir.path().join("token");
        std::fs::write(&token, "tok").unwrap();
        let ctx = |hub: &str, extra: &[&str]| {
            let mut args = vec!["agent-fleet", "--hub", hub, "--token-file"];
            args.push(token.to_str().unwrap());
            args.extend(["--as", root, "--project", "r"]);
            args.extend(extra);
            Ctx {
                cli: Cli::try_parse_from(args).unwrap(),
                paths: Paths { dir: data.clone() },
            }
        };
        let client = ctx(&base, &["goals"]).client().unwrap();

        let add = [
            "task", "add", "task:r/9", "--to", worker, "--goal", "goal:a",
        ];
        let no = task(&ctx(&base, &add), Utc::now())
            .await
            .unwrap_err()
            .to_string();
        assert!(no.contains("has not confirmed"), "{no}");
        let state = client.state().await.unwrap();
        assert!(!state.tasks.contains_key("task:r/9"), "nothing half-made");
        // The lead's own one task goes through.
        let own = ["task", "add", "task:r/8", "--to", lead, "--goal", "goal:a"];
        task(&ctx(&base, &own), Utc::now()).await.unwrap();
        let state = client.state().await.unwrap();
        assert_eq!(state.goal_of(&state.tasks["task:r/8"]), Some("goal:a"));

        let asked = || {
            let data = serde_json::json!({
                "name": "w-2", "agent": "agent:h/s/w-2", "host": "h", "session": "s",
                "repo": "o/r", "branch": "b", "profile": "claude", "brief": "do it", "why": "w",
            });
            let body = serde_json::json!({"type": "spawn.requested", "data": data});
            say(lead, serde_json::from_value(body).unwrap())
        };
        let spooled = || std::fs::read_to_string(data.join("spool.jsonl")).unwrap_or_default();
        for hub in [base.as_str(), "http://127.0.0.1:1"] {
            let sent =
                crate::cli::spawns::send_request(&ctx(hub, &["goals"]), &state, asked()).await;
            assert!(sent.is_err(), "{hub}: {sent:?}");
            assert_eq!(spooled().trim(), "", "{hub}");
        }
        server.abort();
    }
}

/// The repositories of `by_repo` that are on GitHub, and how many entries the others held.
fn on_github<T>(
    by_repo: BTreeMap<String, Vec<T>>,
    forge_of: impl Fn(&str) -> crate::forge::Forge,
) -> (BTreeMap<String, Vec<T>>, usize) {
    let mut asked = by_repo;
    let mut left = 0;
    asked.retain(|repo, want| {
        let github = forge_of(repo) == crate::forge::Forge::GitHub;
        if !github {
            left += want.len();
        }
        github
    });
    (asked, left)
}

#[cfg(test)]
mod migrate_tests {
    use std::collections::BTreeMap;

    use crate::forge::Forge;

    #[test]
    fn migrate_asks_github_for_no_repository_that_is_elsewhere() {
        let tasks = |repo: &str| (repo.to_string(), vec![1, 2]);
        let by_repo = BTreeMap::from([tasks("o/r"), tasks("team/app"), tasks("team/local")]);
        let (asked, left) = super::on_github(by_repo, |repo| match repo {
            "o/r" => Forge::GitHub,
            "team/app" => Forge::Elsewhere,
            _ => Forge::None,
        });
        assert_eq!(asked.into_keys().collect::<Vec<_>>(), ["o/r"]);
        assert_eq!(left, 4);
    }
}
